# tm design

`tm` is a local-first issue tracker for one human and their AI agents: Jira-style planning for the human, a complete `--json` CLI for agents, and code awareness (files, branches, releases, review findings) that neither camp of existing trackers offers. Terms are defined in [GLOSSARY.md](../../GLOSSARY.md); the reasons behind the hardest-to-reverse choices are in [docs/decisions/](../decisions/). The research behind it is in [docs/research/](../research/).

## Audience and scope

- Built for the author's own use first, published under oakoss: `@oakoss/tm` on npm, `tm-cli` on crates.io, command `tm`, MIT licensed.
- Single human per machine. Multi-user accounts and permissions wait for the hosted option.
- macOS and Linux. Windows is deferred; WSL2 is the documented route, with the Workspace on the Linux filesystem.

### v1 and later

| v1 | Before v1, behind an experimental flag | After v1 |
|---|---|---|
| Local store, CLI, TUI, sync-ready data model | `tm serve` and sync, for testing | Stable sync, hosted option, Postgres server backend |
| Import and export | | MCP server (`tm mcp`) |
| Git integration from local history | | Agent dispatch from `@mentions`, two-way sync with other trackers |
| Web UI (`tm ui`), built after the TUI | | Commands run by automation rules |

## Architecture

- **One Rust binary** for the CLI, the Ratatui TUI and `tm serve` ([ADR 0002](../decisions/0002-rust-core-with-typescript-web-ui.md)). One monorepo holds a Cargo workspace (`crates/tm-core`, `tm-store`, `tm-sync`, `tm-server`, `tm-tui`, and `tm-cli`, the published crate that builds the `tm` binary), the web app (`web/`, pnpm) and the npm wrapper (`npm/`). Internal crates are `publish = false`; splitting them keeps incremental builds fast. mise pins Rust, Node and pnpm and runs the tasks; git hooks are lefthook, configured by hand.
- **Web UI** in TypeScript, React and TanStack, using the author's UI component library. Built assets are embedded in the binary; it talks to `tm serve` over JSON plus a server-sent change stream feeding a TanStack DB custom collection. TypeScript types are generated from the Rust types.
- **Local store**: plain SQLite (bundled build), written directly by each `tm` process with `BEGIN IMMEDIATE` and a busy timeout; no daemon ([ADR 0001](../decisions/0001-local-store-is-plain-sqlite-without-a-daemon.md)). All database access sits in one storage module.
- **Read-only Snapshot**: every write publishes a never-modified copy of the store beside it, by SQLite's backup API, switched to a rollback journal, and rename ([research](../research/store/snapshot-publish.md)). A read that may not open the store, as in a sandbox that denies every write, opens the Snapshot with `immutable=1` and warns with the time it was published; writes and `tm export` fail `read_only` instead.
- **Operation log is the source of truth** ([ADR 0005](../decisions/0005-operation-log-is-the-source-of-truth.md)): every change is an append-only operation from v1, written in the same transaction as the tables it updates. The tables are projections that `tm rebuild` regenerates from the log; undo, history and sync all read the log.
- **Invariants**: every operation has a unique ID; a take succeeds only on an unclaimed Issue, never on "already has that value"; links have deterministic keys; a Key is never reused, even after `tm purge`.
- **`tm undo <batch>`** reverts one command's writes, named by the batch id every write reports or a unique start or end of it, by appending operations that restore their prior state ([ADR 0010](../decisions/0010-operations-record-who-an-agent-acts-for-and-undo-names-a-batch.md)). A human's bare `tm undo` reverts their own last command, and repeating it steps back ([ADR 0012](../decisions/0012-a-human-undoes-their-last-command-without-naming-it.md)).
- **Sync** (experimental before v1): Replicas exchange operations with `tm serve`, which orders them and assigns Keys. Synced operations form a hash chain, so `tm sync status` reports synced, pending, behind or forked by comparing chain heads with the server; merge, ordering and versioning rules are in [ADR 0006](../decisions/0006-operation-merge-ordering-and-versioning.md). The server runs on SQLite first; Postgres comes later for hosted or multi-user use.
- **Releases**: oakum bump files and changelogs, with cargo-dist building the binaries for crates.io, Homebrew and the npm wrapper, as oakum itself ships.
- **Schema-version guard**: an older binary refuses a store written by a newer one.
- **Watch list**: Turso DB, re-tested at each minor release against the multi-process and sync tests in [turso-deep-dive.md](../research/sync-engine-spike/turso-deep-dive.md) (scripts in `docs/research/sync-engine-spike/scripts/`).

## Workspaces, Projects and config

- A **Workspace** is a store plus its config. The global one lives under `~/.tm/`, as does tm's own config, never `~/.config/tm.toml`, which is the repo file of a git repo at `$HOME`; others can be created for isolation. Issue data never lives in a code repo ([ADR 0003](../decisions/0003-issue-data-lives-outside-code-repos.md)).
- **Repo scope** works like `bd init`: `tm init` in a repo with no Workspace creates a Workspace dedicated to it.
- **Projects** nest freely; a repo maps to a Project through one file, `.config/tm.toml` (or `.tm.toml` at the root, never both). Without the file, the Workspace maps repos by git remote URL. Monorepos map path prefixes to Projects.
- **Per-machine values never go in a tracked file**, the repo file and the repo's Scheme file included: sync server URLs, hostnames, tokens and paths live in the Workspace or user config, and no command writes them into a tracked file.
- **Config layers**: Workspace defaults, then Project overrides from the repo. Config can be one file or split with `include`, kept under `.config/tm/` in a repo. The Scheme is its own file in each layer, `scheme.toml` in the Workspace directory and `.config/tm/scheme.toml` in a repo, merged by id ([ADR 0022](../decisions/0022-the-scheme-is-read-from-a-workspace-file-and-a-repo-file.md)).
- **Setup wizard**: `tm init` offers **Presets** (for example Minimal, Solo + agents, Jira-style, Release-managed). A Preset only writes config, so everything stays editable.

## Issues

### Identity

- Every Issue has a permanent UUID and a sequential **Key** (`CPL-42`) assigned by one authority ([ADR 0004](../decisions/0004-one-authority-assigns-keys.md)). Provisional Keys (`CPL-~k3f`) exist only while a synced machine is offline and remain aliases forever.
- Ambiguous Key references are refused, never guessed.
- Merging two Workspaces with the same Project key is an import that renumbers incoming Issues and keeps old Keys as source-tagged aliases.

### Built-in fields

Key, type, title, description, status, Assignee, reporter, Agent and Claim, parent, labels, priority, archived, created and updated times, and history. Priority uses five levels (none, urgent, high, medium, low) with renameable labels. Labels compare without case and keep the spelling they were added with. Everything else is a Scheme field.

### Schemes, types and fields

- A **Scheme** defines issue types, their fields, their Workflows and which types may be parents of which. Projects inherit their parent's Scheme unless they override it. Fields are defined once for the whole Scheme, and each type lists the fields it carries ([ADR 0022](../decisions/0022-the-scheme-is-read-from-a-workspace-file-and-a-repo-file.md)).
- **Default types**: Epic, Story, Task, Bug, Sub-task, Spike (covers research and investigation) and Design. Any can be removed; hierarchy limits are off unless configured.
- **Field types**: text, rich text, number, date, boolean, single select, multi select, person, version, URL, Issue reference, file paths and code anchor.
- Behaviour comes from fields, not type names: any type can carry a code anchor or file paths.
- **Description templates** per type (for example Steps, Expected and Actual for Bugs), fully configurable.
- **Acceptance criteria** (a hand-ticked checklist) and a **plan** field are available per type. `tm plan CPL-42 --from <file>` snapshots a plan file's contents with history, so it survives after the file is deleted; a hook can capture plans automatically.
- **Schema as data**: `tm scheme show <type> --json` lists every field, allowed value and per-status requirement.

### Workflows

- Each type has a **Workflow**: statuses, allowed transitions and a configurable starting status. `tm show` names the Statuses an Issue can move to, with each one's category where its name does not give it.
- A Workflow may list the moves each Status allows; a Status it does not list moves to any, and an Issue in a Status the Workflow lacks may move to any, so it can be repaired. `tm move` and the TUI refuse another move, naming the allowed ones. A move tm makes for the user (`tm start`, a parent following its child, `tm git scan` closing on merge) takes the first Status of its category the Workflow allows from where the Issue is: `tm start` is refused when there is none, `tm next` passes such an Issue over and `tm ready` leaves it out, and a parent or a merged Issue is left where it is with a warning, a merged one counted as not moved. `tm undo` restores an earlier Status and an import records one reached elsewhere, so neither is held to the transitions, nor is a merge.
- Every status belongs to one **Status category**: triage, todo, active, done or cancelled. Cross-type features (Triage, ready queue, release notes) read categories, never status names, so cancelled work never counts as shipped. Categories come from the Scheme when read; a status the Scheme does not define reads as triage ([ADR 0007](../decisions/0007-the-projection-does-not-depend-on-the-scheme.md)).
- Workflow rules and required fields are checked when this Replica writes, never on replay: a merge can produce a state no single write allowed, and it is kept rather than refused.
- **Requirements attach to statuses**: "required to enter X", with creation counting as entering the starting status. Agents can file quickly into Triage while work cannot start until fields are complete. A Workflow's Status lists the fields it `requires`; a requirement binds only types that carry the field, and priority `none` counts as unset. A write that enters a Status without them, or clears one while there, is refused with `missing_fields` and its `target`; `tm create`, `tm move` and `tm start` add each field's allowed values and a fix. An Issue short of its first active Status's fields stays in `tm ready`; `tm start` refuses it with the edit that gives them, and `tm next` passes it over, naming that edit when nothing else can be taken. `tm start` gives the assignee itself, so requiring an assignee does not stop a start. A parent following its child, or an Issue `tm git scan` closes, is left where it is with a warning, and a dry run reports the same. `tm undo` and imports are not held to them, as with transitions.
- **Definition of Done**: a Project can define acceptance criteria added to every new Issue, on top of per-type templates.
- Triage Issues are left out of default Views.

### Links and gates

- **Default link types**: blocks, relates to, duplicates, derived from, causes, supersedes. Custom types have an outward name, an inward name and readiness behaviour (blocks, waits for all children, conditional on failure, or none), and are always directional; the built-in types stay fixed ([ADR 0021](../decisions/0021-custom-link-types-are-directional.md)).
- **Gates** wait on outside events: a PR merging, CI passing, a timer, or a human resolving it.
- Parent and child is separate from links and governed by the Scheme. A type may list the types its parent may have, and an empty list means it takes no parent. Writing a parent or a type that would leave a child under a parent its type does not list is refused. A pair already in place when the Scheme began refusing it stays editable, and `tm undo` and imports are not held to the list. `tm list parent:KEY` lists an Issue's open children (`--all` for every one), and `tm show` counts them by Status, finished work first, with archived children counted apart.
- **Parents follow children.** When `tm move` or `tm create` puts a child in an active Status, each parent above it still in triage or todo moves to the first active Status of its own Workflow, in the same batch, so one undo reverts both; the output names each one. A parent never moves backwards and is never closed for its children, since it can carry work of its own: when a child finishes the last open one, tm prints the move that closes the parent, and when a child is open under a finished parent, the move that reopens it. Only these direct writes follow; an import or a merge records what happened elsewhere.
- **Snooze**: `tm defer CPL-42 --until <date>` or `--until-activity` hides an Issue from the ready queue until the date or the next comment or change.
- Links that would create a blocking cycle are refused, since a cycle silently empties the ready queue.
- The ready queue shows what each Issue would unblock, and `tm list` names the open Issues blocking each open Issue it lists.
- `tm ready`, `tm next` and `tm prime` read the ready queue of the Project the directory maps to; what an Issue unblocks, and what blocks it, may be in any Project. Where the directory maps to no Project in the Workspace, `tm ready` and `tm prime` show every Project's queue and warn why.
- `tm list` lists the open work, and a filter narrows it; a filter naming `status`, `category` or `archived` reaches finished Issues too, and `--all` lists every Status. `tm search` is the same command, since a filter of words searches.

### Releases

- Opt-in per Project. A **Component** has its own version line and optional include and exclude path globs (for example `packages/ui/**` excluding `packages/ui/storybook/**`), so an Issue's file paths can infer its Component. Nothing is inferred unless globs are configured; a file in no Component infers nothing, and a file matching two is refused as ambiguous.
- A **Release** is one version, matched from git tags (default pattern `{component}@{version}`, which matches `review-cycle@0.31.0`). Versions come only from tags, never from branch names, so a patch tagged `1.2.1` on a `release/1.2.0` branch ships in `1.2.1`.
- Release notes are generated per Release from the Issues it shipped.
- **Ships in** starts as a plan and is confirmed when the closing commit lands in a tagged Release. **Found in** records where a Bug was observed.
- **Planned bump** (patch, minor or major per Component) is compared with the bump files the Issue's branch adds (oakum/changesets format), and mismatches are flagged.

### Iterations

Optional time-boxed periods (sprint, cycle or any name), off by default, usable as a filter (`iteration:@current`) or Swimlane.

### Short-lists

A Short-list is a named, ordered list of Issues in a Project with the Actors who work through it, saying what to do next apart from priority; an Issue sits on at most one, and finishing it takes it off. `tm next` starts the first unarchived todo Issue on the session Actor's lists that is not an epic, snoozed, blocked, waiting on an answer or claimed, claiming it for an Agent, or with no list the most urgent such Issue in its Project's ready queue that no list holds, and `tm prime` and `tm ready` show those lists first ([ADR 0016](../decisions/0016-short-lists-order-what-to-do-next.md)).

### Comments, mentions and attachments

- Comment threads in Markdown, writable by humans and agents, recorded in the operation log.
- `tm comment KEY --edit ID "<text>"` corrects a plain comment, named by the id `tm show` prints beside it or by a unique start or end of at least 8 hex digits; a person may write `--edit last` for their own latest comment on the Issue, while an Agent must name it. Only its author, or the human an Agent wrote it for, may edit it, and not once retracted; a question, answer or withdrawal is never edited, since its text decides what was chosen. `tm show` marks it edited, search finds its new words, `tm history` keeps the text it had, and `tm undo` restores that text.
- `tm show` prints an Issue's latest 5 comments, from the question it waits on if that is older, and counts the earlier ones, in text and as `earlier_comments` in JSON; `--comments N` or `--comments all` shows more. Commands that answer with the Issue, such as `tm start` and `tm move`, print it the same way. An imported Issue's id at its source, such as Trekker's `TREK-114`, names it wherever a command takes an Issue, after any Key that reads the same; an imported comment's, such as `CMT-243`, names it for `tm show CMT-243`, which shows its Issue with that comment however old, and for `tm comment KEY --edit CMT-243` ([ADR 0013](../decisions/0013-export-carries-the-log-and-issue-records.md)).
- `@mentions` resolve to Actors and create **Notifications**, shown in a personal list separate from Triage. Mentioning an agent only notifies for now. `tm notifications` lists the caller's unread ones, newest first, each with the line that mentions them (`--all` adds the read ones); `tm notifications read ID`, or `all`, marks them read, and `tm undo` marks them unread. A Notification is derived from the operation carrying the mention and its read mark is a record of its own, so neither changes the Issue ([ADR 0019](../decisions/0019-notifications-derive-from-mentions-in-the-log.md)).
- Attachments are stored once per content hash in the Workspace, with a configurable size limit (25 MB default). The web UI previews images; the TUI shows them inline in terminals that support it and otherwise opens them externally.

### Deletion

Everything is soft-deleted: archived, hidden and restorable. `tm purge` is the only permanent removal; agents cannot purge by default, which is configurable. Nothing is ever summarised away.

## Agents

### Interface

- Everything a human can do, an agent can do through the CLI. Every command supports `--json` (or `TM_JSON=1`) with a stable, versioned output schema.
- Errors are structured and carry the fix, for example `{"error":"missing_fields","target":"in_progress","fields":[{"name":"area","allowed":["cli","tui","web"]}],"fix":"tm move CPL-42 in_progress --set 'area=<value>'"}`. A placeholder in a fix is quoted, and a value written as one, such as `<value>`, is refused, so a fix pasted unchanged fails rather than redirecting the shell. In a terminal, humans are prompted for the missing values instead.
- `TM_LOG`, a `RUST_LOG`-style filter, traces each command to `logs/tm.log` under tm's home and never to the terminal ([ADR 0020](../decisions/0020-tm-traces-to-a-file-only-when-tm-log-asks.md)).
- Bare `tm` opens the TUI only on a terminal; without one it prints help, so an agent never hangs in an interactive screen. That help serves people too: commands are listed by use, each in one short line, with the detail in `tm <command> --help`.
- List commands accept `--watch` to stream changes instead of polling. A held Claim lapsing counts as a change though nothing is written, there and on `tm tui`'s screens.
- `tm prime` prints a compact context block for SessionStart hooks: the Scheme, the Project's newest memories, the questions waiting on the caller's human (an Agent's session is told to bring them to its human), the caller's Claims, the caller's Short-lists, the Issues in progress (an active Status, most recently updated first), the ready queue, Notifications, and open Findings or Path Claims touching files in the current diff. It warns when an agent session has no identity set.
- `tm remember "<fact>" [--key KEY]` stores a memory, a durable fact about the Project that a future session needs, as a record of its own ([ADR 0017](../decisions/0017-memories-are-records-of-their-own.md)): attributed, undoable and exported. Without `--key` the key comes from its first words and is numbered when taken, so it never replaces anything; with one, it replaces that memory's body, saying whose text it replaced, or brings back a forgotten one. A body is at most 500 characters, and one that reads much like another names it. `tm memories [WORDS | KEY]` lists, searches or shows them, and `tm forget KEY` drops one, which `tm undo` restores. `tm prime` shows the 10 most recently written with who wrote each and when, and counts the rest. Memories live in the Workspace's store, not in git.
- `tm setup <agent>` adds tm's hooks to the agent's settings for the repo: `tm prime` when a session starts, a heartbeat after each tool use, and releasing the session's Claims when it ends; for Claude Code also each sub-agent's name in its tm commands, a warning before an edit to a file another session's Claim covers, and releasing a sub-agent's Claims when it stops. It shows the exact diff and writes nothing until a person at a terminal says yes, or a person's `--yes` confirms it; an Agent is only shown the diff, since the hooks run commands in every session. `tm setup <agent> --undo` removes exactly tm's entries. A handler is tm's by its command, so running it again adds nothing. Claude Code's handlers exit quietly where tm is not installed. `tm setup claude` writes `.claude/settings.local.json`, one person's settings kept out of commits, since the Workspace is per machine and a clone without tm gains nothing from the hooks; a person at a terminal is asked which file, local first, and `--shared` writes `.claude/settings.json` for everyone who clones the repo. Claude Code merges hooks from both. Where tm's hooks already are, setup updates them in place, and `--undo` removes them from each file that holds them. `tm setup codex` writes `.codex/hooks.json`, whose hooks Codex runs once the project is trusted and each hook is approved in `/hooks`. Current Claude Code and Codex models ship without a built-in todo list, so there is none to turn off.
- `tm guide` prints Agent guidance from the binary, so it matches the installed tm; `tm init` adds a short pointer to it in AGENTS.md or CLAUDE.md on a human's yes, or prints it for an Agent to apply ([ADR 0014](../decisions/0014-tm-adds-its-instruction-lines-only-on-a-humans-yes.md)).
- **Guarantees**: `tm` never runs `git commit`, edits AGENTS.md or CLAUDE.md only to add its own lines on a human's confirmed yes ([ADR 0014](../decisions/0014-tm-adds-its-instruction-lines-only-on-a-humans-yes.md)), never changes git config (including `core.hooksPath`), and writes files outside its Workspace only after a confirmed diff.
- MCP is optional and comes after v1.

### Identity

- The human is set once (`tm whoami`), defaulting to git `user.email`.
- Agents are detected from the variables their harness sets (Claude Code, Codex, Gemini CLI, OpenCode, Cursor), or named with `TM_AGENT`; otherwise the writer is the human. `TM_ACTOR` overrides the human's name and never names an Agent ([ADR 0010](../decisions/0010-operations-record-who-an-agent-acts-for-and-undo-names-a-batch.md)).
- Agent writes are recorded as "agent, on behalf of human". Sub-agents get distinct names from `TM_AGENT`, and in Claude Code from the hooks `tm setup claude` adds, as `<agent_type>-<first 8 of agent_id>` ([ADR 0010](../decisions/0010-operations-record-who-an-agent-acts-for-and-undo-names-a-batch.md)), so history shows which agent did what.
- `tm history CPL-42` reads the log oldest first, a write at a time: when, who and for which human in which session, and the batch to give `tm undo`, marked when an undo reverted it; then each change from before to after under the field label its operation recorded, Links filed under the other Issue included. Claim renewals show only with `--all`, and `--limit N` keeps the latest writes. Your writes show in your zone and others' at the offset they were written at ([ADR 0006](../decisions/0006-operation-merge-ordering-and-versioning.md)); a change that lost its merge or that replay set aside says so.
- An Agent's session is `TM_SESSION`, else its harness's session id (Claude Code's `CLAUDE_CODE_SESSION_ID`, Codex's `CODEX_SESSION_ID` or `CODEX_THREAD_ID`); harnesses that set only a flag name none. When detection names the Agent `codex`, Codex's own id wins over `TM_SESSION`: Codex gives its hook processes neither id, so `tm hook <event> codex` takes the same id from the `session_id` in the hook's JSON on stdin, and with `shell_environment_policy.inherit = "core"` a `TM_SESSION` reaches the hooks but not the Agent's commands. The same policy keeps an exported `TM_AGENT` from the Agent's commands while its hooks still see it, and `tm release --mine` then finds none of that Agent's Claims: name the Agent in the policy's `set` table instead of exporting it. A session id holds only ASCII letters, digits, `-`, `_` and `.`, so no two can look alike. Every operation records the session that wrote it, a sub-agent's being its parent's, which is the one that resumes. A Claim records the session that took it and the git branch it was taken on; the session lets several sessions of one Agent tell their Claims apart ([ADR 0009](../decisions/0009-claims-apply-by-compare-and-set-and-links-are-keyed-canonically.md)). The directory a session last wrote from stays on this machine and is never exported.
- `tm show CPL-42` lists the sessions that wrote the Issue, most recently active first: the Agent, its branch, when it last wrote, what it did (claimed, comments, questions, the Statuses it moved the Issue to, marking the session that set the current one; Claim renewals count toward when, not what), and the command that resumes it, `cd DIR && claude -r ID` or `cd DIR && codex resume ID`, or that it ran on another machine. Claude deletes a session unused for 30 days by default, so an old one may not resume. `tm prime` gives the resume command under a question an Agent asked, and its header names the session's own id.
- `tm sessions` lists the most recently active sessions in the Workspace, 10 unless `--limit` says otherwise: each with its Agent, when it last wrote, the Issues it wrote, most recent first, and its resume command, so a lost session is found without knowing an Issue it touched.

### Claims

- `tm start CPL-42` begins work in one batch, so one `tm undo` reverts it: an Agent claims the Issue (a session already holding it keeps its Claim), the Issue moves from triage or todo to its Workflow's first active Status and, when it moves, starts its parents as `tm move` does, and it gains the human the Agent works for as Assignee when it has none. A human starts work the same way without a Claim. It prints a branch name after the Key and title but creates no branch, since tm runs no git writes; where most of the repo's branches are named `word/…`, the name takes `fix/` for a bug and `feat/` for any other type.
- A Claim protects the work: status and description, Checks once they exist, and the Agent, which only a take or release changes. Another Agent session is refused with the claimant and expiry, unless it passes `--force`; a human's write and a forced one go through with a warning naming the claimant ([ADR 0009](../decisions/0009-claims-apply-by-compare-and-set-and-links-are-keyed-canonically.md)). Comments, links, Findings, attachments and fields such as priority stay open to anyone. A write past the Claim, a human's or a forced one, is recorded in its batch and notifies the holder, which `tm notifications` lists beside mentions.
- Within a Replica, a `tm edit` or `tm move` is checked against the version it was based on; a conflicting change to a single-value field it sets is refused with the current value. `tm show` prints an Issue's version, and `tm edit` and `tm move` take it as `--if-version` for text read earlier. Changes that meet during sync merge by [ADR 0006](../decisions/0006-operation-merge-ordering-and-versioning.md) instead.
- Claims expire after 2 hours by default (`claim_expiry` in `.config/tm.toml`, or `off`). Any write from the holding session renews its Claims, as does `tm heartbeat` from a hook, and `tm heartbeat TM-n` renews one at once; `--for <duration>` and `--no-expiry` cover long jobs. Expiry leaves the status alone and writes nothing: the Claim stops holding, a todo Issue returns to the ready queue, and the holder's next write or heartbeat resumes the Claim unless another Agent took it over. Then that heartbeat, or a write to the Issue, warns the old holder ([ADR 0009](../decisions/0009-claims-apply-by-compare-and-set-and-links-are-keyed-canonically.md)).
- `tm claims` lists who holds which Issue; it, `tm show` and `tm prime` give each Claim's time left, and their JSON carries `expires_in_ms` so an Agent need not read a clock. The hooks `tm setup claude` writes run `tm hook heartbeat claude` after each tool use, `tm hook subagent-stop claude` when a sub-agent finishes, and `tm hook session-end claude` when the session ends, which releases its sub-agents' Claims too, since one cut short gets no SubagentStop; `tm setup codex` writes `tm hook session-start`, `heartbeat` and `session-end codex`, the last within Codex's 3-second limit. The hook heartbeat is silent unless it has a warning this session has not been given, such as a takeover or an identity it cannot resolve: a takeover once per Claim that took over, an error once until a heartbeat succeeds.
- `tm handoff CPL-42 --to <agent> "<note>"` transfers a Claim with context, in one batch: the note is a comment, and the Claim is replaced by one held for that Agent in no session, which `tm prime` shows to its sessions and the first of them to `tm start` the Issue takes. The holding session or the human it is held for hands off; another session needs `--force` ([ADR 0009](../decisions/0009-claims-apply-by-compare-and-set-and-links-are-keyed-canonically.md)).
- `tm ask CPL-42 "<question>"` parks the work on a decision only a person can make, in one batch: the question joins the comments, the Issue's `waiting_on` names the person who answers (an Agent's own human, whose sessions show it; a person names someone with `--of`), and a Claim the asking session holds is handed to its own Agent with no expiry, so no other Agent takes the work while it waits. An Issue that is finished, already waiting or held by another session is refused, checked inside the write. A waiting Issue leaves the ready queue, `tm next` passes it over and `tm start` refuses it. `tm answer CPL-42 "<reply>"` answers the open question it read, refused if another was asked meanwhile, adds the reply and clears `waiting_on`; the asking Agent's next session resumes it with `tm start`. A question may offer replies with `--option` (two or more, distinct, in words rather than numbers, checked where this Replica writes); a reply that is an option's number or words picks it, reported as `choice` in `tm answer`, `tm show` and the asking session's `tm prime`, a number that picks no option is refused, and any other reply is taken as written. At a person's terminal, in text output, `tm answer CPL-42` asks for the reply and a bare `tm answer` walks each question waiting on them, oldest first; anywhere else both are refused rather than left waiting. `tm withdraw CPL-42 "<why>"` settles a question its asker no longer needs answered as `tm answer` does, and only its asker may; the resuming session's `tm prime` says whether the question was answered or withdrawn. Finishing an Issue clears its wait. Only `tm ask`, `tm answer` and `tm withdraw` change `waiting_on`, a Scheme field of the default Scheme until a human Gate replaces it; an Issue record carries neither a question nor a wait, so a record import refuses `waiting_on`.
- **Path Claims** (`--paths`, or the Issue's file-path field) warn, not block, when another agent is about to edit the same files: a file a live Claim names, or one already committed on that Claim's branch and not on the default branch, unless the Agent editing it took that Claim in its session (a sub-agent is an Agent of its own, and a handed Claim is not yet in a session). In Claude Code the hook `tm setup claude` adds before Edit, MultiEdit, Write and NotebookEdit tells the Agent once per Claim and file in its session, so a Claim taking a file later is told too, and says once what it could not check; Codex, with no such hook, sees them in `tm prime`.

## Findings

- A Finding is its own kind of record attached to the Issue under review, not an Issue, following the model of code-scanning alerts rather than issues: most findings are fixed or rebutted within the same change, and making each one an Issue would flood Boards. Deferring a Finding creates a full Issue linked as *derived from* it. Findings show on the reviewed Issue and in their own Views.
- Each Finding has severity and category as Scheme fields, a source Actor (Claude, Codex, a human, a linter), a fingerprint for deduplication, one or more code anchors, optional suggested-fix text and a review-round field.
- A code anchor stores path, line range, commit, a hash of the lines and the snippet text.
- On `tm show`, in `tm doctor` and when a commit touches the anchored file, anchors are relocated: an exact match moves quietly, a close match asks for confirmation, and no match flags the Finding stale with a was-versus-now diff.
- States: open, fixed (links the commit), rebutted (needs a reason) and deferred (creates a follow-up Issue). Stale is a flag on top of any state.
- `tm list --path <file>` returns open Findings and Issues touching a file.
- The importer brings in the review-cycle ledger.

## Checks and Evidence

Off by default. An Issue can carry **Checks**: commands with an expected result. `tm verify CPL-42` runs them and records **Evidence**: command, exit code, output tail, commit, Actor and time. A Workflow can require passing Evidence at the current commit before a done status.

## Git and VCS integration

- **No git hooks needed**: each `tm` command first scans mapped repos for commits since it last looked and processes their trailers and closing branches, so commits from other machines, GUIs and rebases are seen without installing anything.
- **Optional hooks the user wires**: `tm hook prepare-commit-msg` (adds `Refs:` from a Key in the branch name), `tm hook commit-msg` (warns on unknown or ambiguous Keys) and `tm hook post-commit` (processes a commit immediately). `tm hook print lefthook` prints a snippet to paste; `tm` never writes git hook config.
- Works from local git with no host required: a branch containing a Key links automatically, a `Refs: CPL-42` trailer links, and a `Closes: CPL-42` trailer (or `Closes CPL-42`, without the colon) closes the Issue once that commit reaches a closing branch (the default branch unless more patterns, such as `release/*`, are configured).
- `tm git scan` does the closing today: it reads the default branch as the clone last fetched it (the remote's default, else `main` or `master` by its upstream, else that local branch with a warning), moves each open, unarchived Issue a `Closes` line in a commit body names to its done Status, releasing its Claim, and comments the commits and pull requests that closed it, one undoable batch per Issue. That comment records each closing commit as acted on, so an undo or a reopen stays until a new commit closes the Issue again; an old Key and a renamed Project's new one count as one Issue. A word that spells a Key here but is exactly the id one Issue was imported from, such as beads' `cpl-482`, names that Issue rather than the Key, and a commit written before the Project or the Issue its Key names closes nothing, since its line is another tracker's id. A Project is created by `tm init`, or by the records import that names it, so after a records import into a new Workspace history from before then is not read: the imported Issues got new Keys. A restore from an export keeps the original times. Done Issues are skipped and a cancelled one is left with a warning. It fetches nothing.
- An Issue with several linked PRs moves only when the last of them reaches the state.
- A GitHub provider (GitLab later) reuses `gh` auth and adds PR and CI state for gates and transitions. It refreshes on sync, on opening the TUI, or by webhook under `tm serve`.
- The **Development panel** collects an Issue's branches, commits, PRs and CI runs. It is shown in the TUI and web UI; agents fetch it on request (`tm show CPL-42 --dev --json`).
- PR descriptions can be filled with `Closes` lines from linked Issues.

## Automation rules

- Declarative trigger, condition and action entries in config. Triggers: created, transitioned, field changed, link resolved, git event, schedule. Actions: set field, transition, create Issue, add link, claim, notify.
- **Every rule is off by default**; Presets switch bundles on. Shipped rules:
  - a `Closes:` commit reaching a closing branch moves the Issue to done
  - a PR opening moves the Issue to review (with the GitHub provider)
  - all Sub-tasks done notifies the Assignee
  - a Finding going stale notifies the reviewed Issue's author
  - all children done moves the parent to review (starting the parent is built in; see Links and gates)
  - blocker cleared notifies the Assignee
  - stale in progress flags active Issues with no activity for N days
  - orphaned branch flags a merged branch whose Issue did not close
  - reopen suggestion on a new commit referencing a done Issue
  - bump mismatch flags a branch whose bump file differs from the Planned bump
  - release cut notifies Issues in ready for testing to verify in that Release
  - duplicate closes moves a duplicate to done with a pointer to the original

## Search and filters

- One filter language everywhere (CLI, Views, Board columns, Swimlanes, TUI and web UI), in the style of GitHub qualifiers: `key:value` for any built-in or Scheme field, lists (`status:review,testing`), negation (`-type:spike`), comparisons (`priority:>=high`, `created:>2026-10-01`), `OR` and parentheses when needed, functions (`@me`, `@agent`, `@next-release(review-cycle)`, `@today-7d`), `sort:` and bare words for full-text search. Unknown fields or values fail with the valid options.
- Qualifiers: a repeated qualifier means all of them and a comma list means any of them; `-field:a,b` means none of them and also matches Issues with no value. `no:field` and `has:field` test for a value (priority `none` counts as unset), `category:` filters by Status category (it, `is:` and the open-work default place each Issue by its own Project's Workflows, while field and Status names are checked against the directory's Scheme), `is:blocked` matches an open Issue that an open Issue blocks and `is:blocking` one that blocks an open Issue (the ready queue's rule, with archived Issues not open), `blocked_by:` and `blocking:` take an Issue's Key or id and follow its `blocks` Links whatever the Statuses, field names read `-` as `_` (`blocked-by:`), `shortlist:` takes a Short-list's name (its lists in every Project) or id, `project:` takes a Project's key, current or retired, or its id, `session:` takes a session's id or its end as `tm history` shows it (`…6417eead`) and matches the Issues that session wrote, `@me` is the human the filter runs for, and `sort:field` takes the field's natural direction (priority highest first, dates newest first) unless suffixed `-asc` or `-desc`, with unset values last; with no `sort:`, results come most recently updated first. Archived Issues are left out unless the filter names `archived`. Names, enumerated values and people ignore case. Labels and people are free-form: one no Issue holds matches nothing rather than failing. A date field matches one exact day; timestamp comparisons are not supported yet. Syntax not supported yet is refused with a structured error rather than read some other way, so nothing accepted today changes meaning later; error spans count bytes.
- Text: a bare word or a quoted phrase (`login timeout`, `"session expired"`) is a `text:` term, matched word by word on English stems (`timeouts` finds `timeout`), ignoring case and accents, against an Issue's title, description and comments not retracted. Each word must appear but may come from a different place; a comma list (`login,timeout` or `text:login,timeout`) means any of them and `-text:word` none. `title:`, `description:` and a Scheme text field (`notes:word`) match the same way within that field alone. Terms combine with the rest of the filter and keep its default order. The full-text index lives in the projection, so a rebuild makes it again.
- The UIs offer filter chips that stay in sync with the text.
- A search-as-you-type palette (`/` or `Ctrl-K`, `tm find` in the CLI) covers Issues, comments, Findings, file paths, attachment names, Views and Projects. It combines fuzzy matching on Keys and titles (a Rust fuzzy matcher such as `nucleo`, to be evaluated), SQLite FTS5 on bodies and comments, and frecency ranking.

## Views and UIs

- A **View** is a saved, named filter and layout, picked from a sidebar. A **Board** is a View laid out as status columns, each column optionally with its own filter. **Swimlanes** are optional (off by default), group by any field and can have their own filter. Any number of Views per Project, defined in config and editable from the TUI and web UI, which write back to the same config.
- **First TUI screens**: Issue list with filters, Issue detail with history, Triage, Board, ready queue, opened with `tm tui`. The list, Triage, the Board and the ready queue read the Project the directory maps to, and a list filter naming `project:` reads that instead. A release view, the Development panel and a dependency graph with critical path follow. Screens re-read when another process writes and write through the CLI's own paths ([ADR 0018](../decisions/0018-the-tui-opens-with-tm-tui-reads-the-store-and-writes-through-the-cli.md)). Every screen counts the person's unread Notifications in its top line, and `m` lists them, newest first, to open an Issue or mark one read, which `u` reverts. A comment written in the editor that mentions several Actors with one `@word` is held while a picker asks which is meant, or leaves it as text; Esc keeps the comment unwritten.
- Views live in the repo file as `[[views]]` tables: a `name`, a `filter`, a `layout` of `list` (the default) or `board`, a `project` key when the View belongs to one Project rather than whichever the directory maps to, and for a Board optional `[[views.columns]]` (a `status` and its own `filter`, in order; without them, the Scheme's Statuses) and `[views.swimlanes]` (a `field` and its own `filter`). Bands follow the Scheme's order for priority, Status, type and select fields, else names, unset last. A View's filters, Statuses and field are checked when it opens, so a bad View never stops another command. In `tm tui`, `v` lists the Views for the Project and opens one; `e` edits one as its `[[views]]` table in the person's editor, `n` starts a new one and `d` removes one, each shown as a diff of the repo file and written only on `y`, keeping the rest of the file as written. An Agent and a read-only Snapshot see the Views but change none.
- The web UI encodes a View's filter in its URL so it can be shared or bookmarked.
- **`tm ui`** binds to `127.0.0.1` only and opens a URL carrying a random token.

## Import and export

- `tm import` reads JSONL against a published schema and validates it like any other write. Adapters for beads, Trekker, Jira, Linear and GitHub convert into that format (beads and Trekker exist: `tm import --from beads|trekker`); agents can write converters for anything else.
- `--dry-run` previews how source fields map to the Scheme; the TUI edits and saves the mapping.
- Re-runs are idempotent through stored `source:id` metadata.
- `tm export` writes everything that can be exported (Issues, history, comments, attachments, config) in the format `tm import` reads; a round-trip test runs in CI.
- The first write of each day backs its Workspace up as a dated export in tm's home, and old backups are removed by a policy of days, weeks and months set in tm's `config.toml`; a failed backup warns and the write stands ([ADR 0015](../decisions/0015-the-first-write-of-each-day-backs-up-its-workspace.md)).

## Health

- Changing a live Scheme previews its impact before applying it ("makes 14 Issues non-conforming").
- Non-conforming Issues carry `violations[]` in JSON and a marker in lists, and stay editable; only moving into a status that needs the missing field enforces it.
- `tm doctor` groups violations by rule; `tm fix` walks a person at a terminal through them, gives anyone else the command that mends each, or applies a bulk mapping (`--status FROM=TO` moves every Issue out of a Status its Workflow lost). Field renames are explicit migrations.

## Open items and risks

- Sandboxed agents see data as of the last Snapshot, and a writer that crashes or fails to publish delays the next one. A long-lived sandboxed reader reopens the Snapshot when a publish replaces it, as the TUI does ([ADR 0018](../decisions/0018-the-tui-opens-with-tm-tui-reads-the-store-and-writes-through-the-cli.md)).
- Replaying offline operations on top of the server's and compacting the operation log are not yet designed.
- Copilot and Cursor identity variables are unverified.
- Many users alias `tm` to `tmux`; ship a longer second binary name as a fallback.
