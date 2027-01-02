# Changelog

## 0.9.0 (2027-01-02)

### Added

`tm doctor` on a healthy store gives the date of the newest backup and whether it can be read, and names any backups `tm export --dated` kept from being replaced. It warns when that backup cannot be read, and how to write a fresh one, and when it holds records the store does not, as after the store lost its last writes or an older backup was restored. It also warns when the backups cannot be looked at, as on a disk that is not mounted, and when something else has a backup's name. None of these changes its exit code. `--json` gains `newest_backup` and `kept_backups`.

`tm history` shows what changed when someone rewrites a long text, such as a description or a plan, instead of only its size, and what an edited comment or Check said before: the lines lost and gained, and in a line mostly kept, the words marked `[-lost-]` and `{+gained+}`. `--json` gives an edited Check's earlier text as `before`.

`tm show KEY --dev` lists the branches named for an Issue, and the commits with a `Closes` or `Refs` line for it, each with its date, subject and whether it is on the default branch yet. `--json` carries them as `dev`. It reads the local repository when asked, and says so when it cannot read all of it.

`tm show KEY --dev` says which Release each merged commit shipped in, such as `ships in review-cycle@0.53.0`, or that it is not released yet, in a repo that uses oakum bump files. It reads the bump files the commit added and the repo's tags (`name@1.2.3`, `name/v1.2.3`, `name-v1.2.3`, or `v1.2.3` where no tag names the Component), with nothing to configure. A commit with no bump file is told as such, since it may still have changed what ships. `--json` has it as `ships` on each commit.

`tm shipped` lists the Issues merged and not released yet, by Component, each with the level its bump files ask for and its pull requests. `tm shipped v0.9.0`, or `tm shipped review-cycle@0.53.0`, lists the Issues in that Release. Issues that ask for no version bump are counted apart, so no merged Issue is left out, and a name that is no Release is answered with the nearest ones.

`tm show KEY --dev` and `tm shipped` count a change as released by the first Release that used its bump file up, and a repo that moves from `v1.2.3` tags to `name@1.2.3` ones keeps the plain tag for what that shipped.

### Fixed

On macOS a write clones the store for the read-only Snapshot instead of copying it, so its time no longer grows with the Workspace: on 10,000 Issues, `tm comment` takes about a third of the time it did. Where a clone is not possible the store is copied as before. A write no longer warns that the Snapshot was not updated when it was and only the checkpoint after it failed.

`tm findings --json` and `tm memories --json` give as `total` how many matched, as `tm list` does, and as `held` how many there are to filter: a Project's, an Issue's with `--issue`, or this repo's with `--path`. `total` was the number held, so a Project whose Findings are all settled read as having open ones. `tm findings --state all` no longer advises `--state all` when nothing matches.

`tm doctor` finds damage to the store, which it used to pass: a record that does not match its hash or is gone from the log, and faults in the database file, even one too damaged to open. It names what is damaged, exits 1, and lists every backup with how many of the log's records it lacks and how many it holds that the log does not. Choosing one and restoring it is left to a person. Where it can read only the Snapshot, as in a sandbox, it now says the store was not checked and exits 1. `--json` gains `damaged`, `file_faults`, `store_checked` and `backups`. `tm export` refuses a log with a damaged record instead of writing it out, and a damaged index no longer makes it write a file `tm import` refuses. Errors from a damaged store name `tm doctor`.

The diff tm shows before it writes a file, as in `tm scheme edit`, `tm setup` and saving a View, shows only what changes, with up to three lines around it. It repeated every line between two edits as if it had changed. It also says when a file's final newline comes or goes, shows control and hidden characters as text, so a file cannot disguise what you say yes to, and in `tm tui` says when there is more below.

`tm heartbeat`, which the hooks run after every tool use, no longer starts git or takes the write lock while none of the session's Claims is due for renewal and none was taken over. An identity it cannot resolve is told when a Claim comes due or was taken over; a Claim with no expiry never comes due.

`tm export --dated` no longer replaces today's backup when that one holds records the log has since lost, as after restoring an older backup. It keeps the earlier file as `<date>-kept.jsonl` beside the new one and says so. A backup from today that it cannot read is kept the same way.

`tm git scan` says when it may have read the wrong branch because git cannot read a damaged `main` or `master`, local or on origin, or because `origin/HEAD` points at a branch that is damaged or gone. It used to read another branch without a word, so a finished Issue could stay open with no reason given. `tm show --dev` says so too, and so do `tm prime` and the edit hook when they check Path Claims. When no branch is left to read, the error names each damaged one, and says how to repair origin's when only those are damaged. The advice for an origin never fetched now fetches first; `git remote set-head` alone failed there.

`tm setup claude` and `tm setup codex`, with `--undo` too, leave a settings file alone when its `.claude` or `.codex` folder is a symlink. They used to write or delete the file the link led to, while the diff showed a path inside the repo. The refusal, as for a settings file that is a symlink, now names the real file and lists the hooks of tm's to add or take out there by hand, and `tm init` no longer sends you to a setup that would refuse. An undo that deletes a file now ends with "Deleted", as its question does, and an undo says to commit the file only where git tracks it.

`tm setup claude --undo` says which files it will delete. Undoing tm's hooks in both settings files asked only to "Remove tm's hooks from" them, even when that deleted one or both, as it does a file left with nothing else in it. The question now says "Delete" for a file that goes and "Remove tm's hooks from" for one that stays, for one file as for two, and the diff above it, `--json`'s too, shows a deleted file as `git diff` does, with `+++ /dev/null`.

## 0.8.0 (2026-12-24)

### Added

`tm scheme check FILE` judges a repair while a Scheme file cannot be used, where it used to stop at the broken file's error. It shows that error, then what the repair does compared with the Scheme without the broken file, or the built-in Scheme when the other file needs it; `--json` gives the error as `broken` and the comparison as `compared_with`, `without_it` or `built_in`. A repair with a fault of its own is refused with that fault. When both files are broken the Workspace's is repaired first, judged without the repo's, which is named as next (`repair_next`), and a change to the other file is judged only when it mends the broken one. `--against REF` compares with a commit whose file was broken the same way. The error a broken Scheme file gives now names `tm scheme check` as its fix.

`tm scheme check` and `tm scheme edit` tell which Issues a Link holds back, and which cycles one closes, by the Statuses the change leaves finished. They went by the Scheme before it, or by the built-in Statuses while a file was broken, so a cycle could go unnamed. A Workspace change that breaks the repo's file is named in the error.

`tm doctor` exits 1 when a logged operation did not apply, the store cannot read its Issues or a Scheme file cannot be used, where it always exited 0, so a script or CI can gate on it. `tm doctor --strict` also exits 1 when an Issue breaks its Scheme, or when no Issue could be checked. The report prints either way, and `--json` still gives it as `data`, where the new `healthy` says whether it passed. Lost Claims never count.

`tm create`, `tm edit` and `tm move` take a field as its own flag: `--priority low` means `--set priority=low`. An Issue's Status still changes with `tm move`, which `tm edit --status` names.

`tm list` and `tm search` find an Issue by its Key or by the id it was imported from: `tm list ui-9re.5` lists the Issue that came from that bead first, finished or not. The id is matched as a word in any filter, and `tm list` and `tm show` take it with its system too, such as `beads:ui-9re.5`.

Findings show where the work is. `tm list --path FILE` lists the open Issues whose file-path field or Claim names a file or directory, and the open Findings on it, or the settled ones too with `--all`. `tm prime` shows up to five open Findings on files the checkout changes. `tm show` lists the Findings deferred to an Issue and names the command for its settled ones, and `tm findings` gives each one's reason.

`tm import --records` brings a tm export's Findings with it: each with the Issue it is on, how it was settled, and who added and settled it and when. Importing again writes nothing, and a Finding settled in tm since keeps its state.

`tm import --findings FILE` adds a whole review's Findings at once, from JSONL any reviewer can write (`docs/specs/review-record.schema.json`). It is one batch, which `tm undo` with the batch it prints takes back, and the same review sent again writes nothing. A later review reopens a fixed Finding it raises again, and only a fix changes one rebutted, accepted or deferred. A records import stopped by something in the store no longer says to fix the file.

An Issue under a parent whose type its own type does not list, as a Scheme change, an import or `tm undo` can leave, now breaks a rule of its own. `tm doctor`, `tm show`, `tm list` and the other lists of Issues report it, `tm scheme check` and the Presets `tm init` offers count the Issues a change would leave so, and `violations` in JSON gains the rule `parent_type`, with the `type` and `parent_type` that do not go together. `tm fix` asks for another parent, for a type that fits under the parent it has, or for `-` to clear the parent; an Agent gets the command for each, with the types it may take. The Issue stays editable, and no write is refused that was not before. Where a Scheme file already lists parent types, `tm doctor` may list Issues it did not before upgrading.

`tm fix` no longer counts as skipped a Violation that a later answer mended.

`tm finding` records what a review found about the code, on its Issue and by file, and how each point was settled: fixed, rebutted, accepted with a reason, or deferred to an Issue. `tm findings` lists the open ones and searches the rest, and `tm show` lists an Issue's.

Messages that misled or left something out:

- `tm export` records how many operations and Issues it holds, and `tm import` refuses a file holding another number, which was cut short. A file from an older tm has no counts, so importing it warns that tm cannot tell. To import part of an export with `--records`, remove its header line.
- `tm import` of an older export of the same Workspace says how many newer operations the Workspace holds and exits 0, where it was refused. A refusal now gives how many of the export's operations are `missing`.
- An open Issue under a finished parent is offered `tm edit KEY --no-parent` beside reopening the parent, in `data.next` too.
- `tm next` says how many Issues are snoozed when it finds nothing to take, as `tm ready` does.
- `tm import --records` says that it leaves Gates out.
- `tm setup codex` says that its file is shared once committed, and no longer says to commit it where git ignores it.
- A write whose hint about its parent cannot be worked out reports the write and a warning, where it reported a failure.

A command line tm cannot read now says what to run instead. `tm comments KEY`, `tm children KEY` and `tm close KEY` name the command that does it, `--description-file FILE` names the line that pipes the file in, and any other mistake names the command's `--help`. `tm list --status todo` filters as `status:todo` does, `tm show KEY --comments` shows every comment, and a Link name tm lacks is refused with the valid ones and the one it begins as. `tm import --findings --json` gives an unknown Issue as `reference`.

### Fixed

A `tm create` missing both a field every Issue needs, such as its title, and one its starting Status requires names them all in one refusal, with one fix that gives them all. It named only the first group, so following the fix was refused again for the rest.

`tm finding add` names what it did not keep when tm already holds the Finding, such as a new Issue or severity, and `--json` lists the fields as `not_kept`. What a Finding holds is fixed when it is added; only its state changes.

A Workspace or an export holding something a newer `tm` wrote now answers `upgrade_required` and says to upgrade, where it used to stop with a parse error that read as damage. Releases up to 0.7.0 keep the old error, which they give on a Workspace holding a Finding.

## 0.7.0 (2026-12-23)

### Added

The Scheme is read from config. A Workspace's `scheme.toml`, in its directory under `~/.tm/workspaces/`, can add custom fields for every Project in it, and a repo's `.config/tm/scheme.toml` can add, replace or remove them for the Projects its repo file maps, under `[projects.KEY]`. A field takes a `type` (text, rich_text, number, date, datetime, boolean, single_select, multi_select, person, issue_reference, version, url or file_paths), an optional `label` and, for selects, `options`; `remove.fields` drops one a layer below defined. Built-in fields cannot be replaced or removed, except `plan`: a file may remove it, or define it as long as it stays `rich_text`. A Scheme file that cannot be used stops every command with the code `invalid_scheme`, naming its file and line, while `tm doctor` still runs and reports it. With no Scheme file, nothing changes.

An Issue can carry Checks, items ticked by hand that show its work is done. `tm check KEY TEXT` adds one (`-` reads it from stdin); `--edit ID TEXT` gives one new text, and `--tick`, `--untick` and `--remove` change one, each named by the end of its id. `tm show` lists them with how many are done, and gives `checks` in its JSON; `tm history` and `tm undo` cover each change. A live Claim protects them as it does the Status and description: another Agent session is refused unless it passes `--force`, and a person's change goes through with a warning.

A Scheme file can give a Project's Definition of Done, `definition_of_done = ["Tests pass", "Docs updated"]`: every new Issue starts with those Checks, written in its create after its type's Description template, so one `tm undo` takes them with it. The Workspace's list applies to each Project until a Project's tables in the repo's Scheme give their own, `[]` included. A blank or repeated Check is refused at its line. `tm scheme show` lists the Definition of Done, with `definition_of_done` in its JSON. An older tm does not read Scheme files, so an Issue it creates starts without these Checks.

An Issue type in a Scheme file can give a `description_template`, such as Steps, Expected and Actual for bugs: a new Issue of that type starts its description from it unless one is given. A blank template is refused at its line. A description still equal to its type's template does not meet a Status that requires a description: `tm move`, `tm start`, `tm create` and `tm git scan` name it as `description (still its type's Description template)`, their fix pipes the text in with `--set description=-`, and their `--json` marks the field `"unfilled": true`. An Issue already in such a Status breaks the rule `unfilled_template`, which `tm show`, `tm list`, `tm doctor` and `tm fix` report. The template is stored as written: an `@name` in it mentions no one, and its HTML entities are not warned of to the creator. `tm scheme show` notes which types have one and prints it for a type, with `description_template` in its JSON, and `tm prime` lists the types that have one.

A `-` value run at a terminal, as in `--set description=-`, now says how to pipe one in.

`tm doctor` lists the Issues that break their Project's Scheme, grouped by Project and rule: one line per Violation, such as `TM  todo requires area: TM-1, TM-2`, and `violations` in its JSON, each rule with its Project and the Keys of the Issues that break it. It checks the Projects the repo file maps, whose Scheme files the repo reads, and counts the Issues of other Projects as `unchecked`. It says `every Issue in TM fits its Scheme` when none break it. While the Scheme file cannot be read, the Issues cannot be, or the repo maps no Project the Workspace has, it checks none, says why, and in JSON gives `violations` as null with the reason in `not_checked`.

`tm fix` mends the Issues that break their Scheme. At a terminal it asks about each Violation in turn: a value for a missing field, whether to clear a field the Issue's type does not carry, a Status of the Workflow, or a type the Scheme knows. A blank answer skips one, and end of input stops. An Agent, a pipe or `--json` gets each Violation with the `tm edit` or `tm move` command that mends it. `tm fix --status FROM=TO` moves every Issue in a Status its Workflow no longer has, each as its own move. It goes on past an Issue it cannot move and then fails with `not_moved`, listing every Issue it moved and every one it could not, with the reason. It works on the Issues `tm doctor` checks: archived ones included, only those of the Projects the repo file maps, with the same warning for the Issues of other Projects. When `tm doctor` would check none, as when the repo maps no Project the Workspace has, it fails with `not_checked`. `tm doctor` points to `tm fix` when it lists Violations.

A Gate holds an Issue back on something outside tm: a time, or a person's answer. `tm gate KEY --until WHEN` adds a timer, where WHEN is a duration such as `3d`, a date `YYYY-MM-DD` (its start, in local time) or an RFC 3339 time, and a time already past is refused. While it holds, the Issue leaves the ready queue, matches `is:blocked`, shows `[blocked by a Gate until …]` in `tm list` (and `gated_by` in its JSON), `tm next` and Short-lists pass it over as `gated`, and `tm start` refuses it with the command that lifts it. A timer is judged against the reader's clock, so nothing is written when it passes. `tm gate KEY --lift ID` lifts one by the end of its id, and `tm undo` puts it back. `tm show` lists an Issue's Gates and gives `gates` in its JSON, and `tm history` shows each one added and lifted.

A question `tm ask` writes is now a human Gate naming who answers, so an Issue waiting on an answer also matches `is:blocked` and shows `[blocked by a Gate on kim's answer]` in `tm list`; `tm show` gives the Gate in `gates`, and `tm history` shows it added and lifted. `waiting_on` reads that Gate, so `tm ask`, `tm answer`, `tm withdraw`, `waiting_on:` filters and the ready queue behave as before. `tm gate --lift` refuses a question's Gate, which only an answer or withdrawal settles, and finishing the Issue still clears the wait. A wait written before Gates, as `waiting_on` alone, still waits and is answered the same way.

`tm import --from beads`, `--from trekker` and the beads import `tm init` offers no longer refuse an Issue whose type the Scheme lacks, such as a beads feature, which tm reads as a story, under a Scheme without stories. It becomes a task, or without that type the Scheme's first one other than epic, and keeps its original type as a `beads-type:` or `trekker-type:` label. Under the built-in Scheme nothing changes.

`tm import --from beads`, `--from trekker` and the beads import `tm init` offers write each Issue's Status as the first Status of its category in the Issue type's Workflow, so a Scheme that renames Statuses still imports: beads `in_progress` lands in the first active Status, `closed` in the first done one, and Trekker's `wont_fix` in the first cancelled one. A type whose Workflow has no Status of that category is refused as before, naming the Status. `tm init` reads the repo's Scheme file for the new Project, so its import lands where `tm import` would, and a Scheme file it cannot use stops it. Under the built-in Scheme nothing changes.

A Scheme file's fields can be of type `issue_reference`, naming another Issue. `tm create`, `tm edit` and `tm move` take it by Key or id with `--set FIELD=KEY` and store the Issue's id; `tm show`, the change lines and `tm history` name it by Key, while `tm show --json` keeps the id under `fields` and names each such field's Issue by id and Key under `references`, as it does `parent`. A value that names no Issue, such as text a field held before it became a reference, shows as `TM-1 (names no Issue)` and carries `"missing": true` in JSON. An Issue that does not exist, or the Issue itself, is refused, and so is a blank value, with `tm edit` pointing at `--unset FIELD` to clear one. `tm export` writes it as the target's `tm:` source, and anything else, such as an id no Issue here holds, as it is, and a record import writes it after every Issue in the file exists, as it does `parent`, so a record may name an Issue on a later line. A record from a tm export whose reference field holds anything but a `tm:` source, such as text kept from before the field became a reference, is refused before anything is written, rather than read as a Key that names some other Issue. A filter such as `found_in:TM-1` matches it by Key or id, as `parent:` does, and `has:` and `no:` work.

The Workspace's Scheme file defines Link types under `[link_types.<id>]`, each with an outward name, an inward name and a readiness: `blocks`, `waits_for_children`, `on_failure` or `none`. `tm link` and `tm unlink` take a defined type by its id or either name, `tm show`, `tm history` and `tm undo` name it, `tm scheme` lists every Link type, and a record export carrying one imports again; an import into a Workspace that lacks the type is refused, naming the `[link_types]` entry to add. A repo file's Project table refuses `link_types`, since a Link can join two Projects; a built-in id, a name meaning two types and an inward name that reads as the type's id are refused too. A Link of a type the Scheme no longer defines reads from its target as `is the target of <id> from`, and `tm unlink` removes it by its id, named from its source. A type of `blocks` readiness holds its target back wherever `blocks` does: the ready queue, `is:blocked` and `is:blocking`, `blocked_by:` and `blocking:`, the `[blocked by]` marker, what `tm ready` says an Issue unblocks, `tm next` and Short-list order. A Link that would close a cycle through any mix of such types is refused, its `relation` naming the type written; `tm show --json` gives each Link's `readiness`, and `tm ready` names the type behind each Issue it unblocks. A type of `waits_for_children` readiness holds its target back while its source or any Issue below the source is open, so a finished parent with an open child still holds it, and `blocked_by:` and `blocking:` count those Issues; a Link or a parent change that would make an Issue wait, through such a type, on what waits on it is refused. A type of `on_failure` readiness makes its target a fallback, held back while its source is open or done, archived or not, and ready once the source is cancelled; `tm show` says whether a fallback waits, is no longer needed or is released, and `tm ready` says it unblocks the fallback if cancelled. `tm scheme check` names, for each Link type whose readiness a Scheme change alters or drops, the open Issues its Links point at, and any cycle of held Links among open, unarchived Issues that the change would newly make hold.

Set `branch_prefix = "always"` in .config/tm.toml to keep `tm start`'s `feat/` and `fix/` branch suggestions after merged branches are cleaned up, or `"never"` for plain names. The default, `"auto"`, still guesses from the repository's branches, and now warns when git cannot list them. Upgrade every tm that reads the repository before adding the key: an older tm refuses the file.

`tm init` offers a person at a terminal a Preset, a Scheme and Views to start from, picked by number or name, in a new repo or one that already uses tm. Minimal has epics, tasks and bugs in Todo, In Progress, Done or Cancelled. Jira-style adds stories, sub-tasks, a Backlog and In Review, moves work one step at a time, sets which types go under which, starts bugs from a Steps, Expected and Actual template that must be filled in before work begins, and adds Board and Backlog Views. A Preset is written as config, `.config/tm/scheme.toml` and the Views in `.config/tm.toml`, shown before the yes that writes them and editable after. Enter keeps the types and Statuses there are. A repo that already has a Scheme file is offered none; an Agent, a script and `--yes` install none and are told how a person chooses one.

In a repo that already uses tm, the offer also shows what the Preset would do to its Issues, as `tm scheme check` does. A View whose name is already taken is left out, as is a Preset the Workspace's Scheme file does not fit, each saying why.

`tm move` to a Status category the Issue's Workflow has no Status in, such as `triage` under Minimal, lists the Statuses it does have, not an empty list.

`tm init` in a repo with a Scheme file git does not have yet lists it among the files to commit.

Adding or editing a View, from `tm init` or `tm tui`, keeps a repo file's Windows line endings rather than rewriting every line.

A person at a terminal whose `tm create`, `tm move` or `tm start` lacks a field the Status requires is asked for each, with its allowed values, and the command goes on with the answers. Where the refusal's fix is an edit first, as for `tm start` or a `tm move` needing a field of several values, the answers are written as that one edit, then the command runs again. A blank answer or end of input stops with the refusal as before. An answer written as a placeholder such as `<value>`, or not among the field's allowed values, is refused and asked again. A field asked for once and still lacking ends the command with the refusal. An Agent, a pipe and `--json` still get `missing_fields` with its fix.

`tm export`'s issue records now carry each Issue's Checks (id, text and whether done), and `tm import --records` brings them back, so a record export and re-import keeps them. A Check's text is trimmed as `tm check` trims it. A re-import adds a new Check, compares a held one's text and done three ways as it does fields, reporting a conflict when both sides changed it, removes one gone from the source and restores one that comes back, leaving a Check tm removed or restored as tm left it. A repeated or blank Check id, or a blank Check text, in a record is refused before anything is written, and in this Workspace's own export a Check id naming no Check on the Issue is refused.

A Scheme change tm never saw, by a pull, a branch switch or a hand edit, is now told once, when the next command whose output someone reads opens the Workspace: "the Scheme changed since tm last read it here: N new Violations on M Issues; tm doctor lists them". Each repo directory keeps its own record in the Workspace, so worktrees on different branches do not warn each other. A first read, a change that leaves the resolved Scheme the same (such as a comment), a hook, `tm heartbeat`, the TUI and a watch tell nothing, and `tm scheme edit` records what it writes for the repo directory it ran in; other directories are told on their next read, since its preview checked only that repo's Issues. A repo that maps no Project the Workspace has is told why on each command until it does, then told the change. `tm export --dated` now gives the warnings every other command gives, and `tm doctor` gives the notice.

`tm scheme check FILE` shows what a Scheme change would do before it takes effect. It judges every Issue of the Projects this repo maps under the Scheme now and with FILE in place of the Workspace's Scheme file, or the repo's when FILE has a `projects` table, and lists how many Issues it makes non-conforming, by rule the Violations it adds and mends, the fields it drops that Issues hold values for, and the types and Statuses it removes that Issues are in. `tm scheme check --against REF` compares the repo's Scheme file at a git commit, such as `main`, with the working tree's, to see what a branch's Scheme change does before it merges. It writes nothing.

`tm scheme edit` opens the repo's Scheme file in your editor, or the Workspace's with `--workspace`; a file that does not exist yet opens on a commented example, and quitting without a change writes nothing. When you save, it shows the diff and what `tm scheme check` reports for the change, and writes the file only when you answer yes. A Scheme that does not parse is refused at its line, and a file changed by another hand while it was open is left alone; either way, and when you answer no, the edit is kept in its draft file. A Scheme file that no longer parses opens too, so it can be repaired, and its change is previewed against the Scheme without it, or the built-in Scheme when the other Scheme file needs it. When the repo's Scheme file fails too, a repair of the Workspace's is previewed without it: the preview shows the repo file's error first and says to answer no and put back what it needs, or repair it next, so neither file waits on the other. An Agent, or any run that is not a person at a terminal, is refused before an editor opens and pointed at `tm scheme check FILE`.

A Scheme file's `[types.ID]` can list the types an Issue's parent may have, as `parents = ["epic"]`; `parents = []` takes no parent, and a type without the list takes a parent of any type. `tm create --parent`, `tm edit --parent` and a type change through `tm edit --set type=` are refused with `parent_type` when they would leave a child under a parent its type does not list, naming the child, the parent and the allowed types; `tm create` and `tm edit` refuse before reading piped text. A parent and child already in place when the Scheme began refusing them stay editable, and `tm undo` and imports are not held to the list. `tm scheme show` names a type's parent types, and `tm scheme show --json` gives them as `"any"` or the list. A Scheme file is refused at its line when a type lists a parent type twice or one no layer defines, or when the file removes a type another lists as a parent.

A command run in one Project's directory checks and shows another Project's Issue by that Project's own Scheme: the repo file's tables for it when the repo maps it, else the Workspace's. `tm edit`, `tm move`, `tm show`, `tm history`, `tm export`, imports and the TUI's moves no longer refuse a field only the other Project defines, or read its values by the wrong type. In a filter, field and Status names are still checked against the directory's Scheme, while `category:`, `is:` and the open-work default place each Issue by its own Project's Workflows, so `tm ready` sees a blocker in another Project's done Status as finished.

`tm scheme show` lists the Scheme the working directory's Project uses, its Workspace and repo Scheme files included, and marks each field a file defines with where it comes from: `[from the Workspace's Scheme]` or `[from the repo's Scheme]` in text, and `from` (`built_in`, `workspace` or `repo`) in `--json`. A select field lists its options. Outside any repo file it shows the built-in Scheme with a warning saying so. A Scheme file that cannot be used stops it with `invalid_scheme`, and a repo file naming a Workspace this machine lacks stops it with `unknown_workspace`, as other commands do.

A Scheme file's `[workflows.ID]` can list the moves its Statuses allow, as `transitions = [{ from = "todo", to = ["in_progress", "cancelled"] }]`. A Workflow without the list, or a Status it does not name, allows any move, and `to = []` makes a Status final. `tm move` and the TUI refuse another move with `invalid_value`, naming the Statuses the Issue may move to; `tm move` refuses before reading piped text. `tm show`, the TUI's Status pickers and `tm scheme show` offer the same moves, and `tm scheme show --json` gives a Workflow's `transitions` as `"any"` or that list. `tm start`, a parent following its child, and `tm git scan` closing on merge take the first Status of the category the Workflow allows from where the Issue is: `tm start` is refused when there is none, `tm next` passes such an Issue over as `cannot_start` and `tm ready` leaves it out, a parent is left where it is with a warning, and `tm git scan` counts a merged Issue it cannot close as not moved, naming the moves it does allow, and retries it on the next scan. `tm undo` and imports are not held to the transitions. An Issue in a Status its Workflow lacks may move to any Status, and `tm show` now lists them all. A Scheme file is refused at its line when a transition names a Status its Workflow lacks, lists a move twice, or moves a Status to itself.

A Scheme file's `[types.ID]` can list the Scheme fields the type carries, as `fields = ["severity"]`. A type with no list carries every field, and every type carries the built-in fields and `waiting_on`. `tm create`, `tm edit` and `tm move` refuse to set a field the Issue's type does not carry, and refuse a type change that would leave the Issue holding such a value unless the same command clears it. A value the Issue already holds for a field its type stopped carrying still reads back and can be cleared. `tm scheme show TYPE` lists only the fields the type carries, and `tm scheme show` prints each type's list. A Scheme file is refused at its line when a type lists a field twice, a field every type carries, or one no layer defines, or when it removes a field a type still lists.

A Scheme file can add, replace or remove Issue types and Workflows, by id as it does fields. `[workflows.ID]` takes a `start` and its `statuses`, each an `id`, an optional `label` and a `category` (triage, todo, active, done or cancelled); `[types.ID]` takes an optional `label` and its `workflow`; `remove.types` and `remove.workflows` drop inherited ones, the built-in `default` Workflow included. An Issue whose type or Status the Scheme no longer defines reads as Triage and stays editable. A Scheme file is refused at its line when a type names a Workflow that does not exist, a Workflow starts in a Status it lacks, has no Statuses or lists one twice, a Workflow a type uses is removed, or no type is left. `tm scheme show` marks types and Workflows a file defines, and `--json` gives each a `from`.

`tm defer KEY` snoozes a todo Issue: `--until WHEN` for a duration such as `3d`, or until a date `YYYY-MM-DD` (its start, in local time) or an RFC 3339 time, and `--until-activity` until its next comment or change, whoever makes it. A snoozed Issue leaves the ready queue, and `tm next` and Short-lists pass it over as `snoozed`, but it is not blocked and still blocks what it blocks. When it ends is judged as the Issue is read, so nothing is written. `--clear` ends it early. `tm start`, or any other move out of todo, clears it in the same batch, and `tm undo` restores it unless activity had already ended it. `tm list` marks each one `[snoozed until …]` (and `snoozed` in its JSON), `is:snoozed` finds them, and the ready queue in `tm ready` and `tm prime` ends with how many Issues only a snooze keeps out of it and which is back first, with `snoozed` in their JSON. `tm show` prints the snooze and gives `snoozed` in its JSON, and a record export and import carry it as `snooze`. The first command after upgrading rebuilds the store's projection.

A Scheme file's Workflow Status can list the fields it `requires`, such as `{ id = "doing", category = "active", requires = ["area"] }`. An Issue cannot enter that Status, be created in it, or clear one of those fields while there: the write is refused with `missing_fields` naming the `target` Status, and `tm create`, `tm move` and `tm start` add each field's allowed values and a fix that gives them. A requirement binds only types that carry the field, and requiring `priority` means a priority other than `none`. An Issue short of its first active Status's fields stays in `tm ready`; `tm start` refuses it with the edit that gives them, and `tm next` passes it over, naming that edit when nothing else can be taken. Since `tm start` assigns the Issue, requiring an assignee does not stop a start. A parent following its child, or an Issue `tm git scan` closes, is left where it is with a warning; `tm git scan --dry-run` reports the same, and a later scan retries. `tm undo` and imports are not held to these requirements. `tm scheme show` lists each Status's requirements. A Scheme file is refused when a Status requires a field twice, one no layer defines, or one no write gives a value, such as `created` or `archived`, or when it removes a field a Status still requires.

`tm plan KEY --from FILE` records a plan file's contents on an Issue (`-` reads stdin), so the plan outlives the file and each snapshot stays in `tm history`; `tm plan KEY` prints it, byte for byte into a pipe or file and with control characters escaped at a terminal. It lives in a new built-in `plan` field every type carries unless its Scheme lists the type's fields without it. Text `tm show` gives the plan's length in its place, and its JSON the full text. A blank plan, or a FILE that is not a regular file, is refused, an unchanged one writes nothing, and an `@name` in it mentions no one. A live Claim now protects the plan as it does the status, description and Checks, so another Agent session needs `--force`. A Scheme file that defines its own `plan` field must keep it `rich_text`; one giving it another type is refused at its line.

Three of a Scheme field's types take only values of a set shape: `version`, a semantic version such as `1.2.0` or `2.0.0-rc.1`; `url`, an absolute http or https URL; and `file_paths`, paths relative to the repo root written with `/` and no `..`, held as a set. A value of another shape is refused with `invalid_value`. `tm create --add FIELD=VALUE`, and `tm edit --add` or `--remove FIELD=VALUE`, change a field that holds several values, `file_paths` and `multi_select` alike; `--set` or `--unset` on one of them, `--add` on a field that holds one value, and an option a `multi_select` lacks are refused, though a value the Issue holds can always be removed, even after the Scheme drops its option or its field, and a value given twice to `tm create` is written once. Filters match the new types exactly as written, such as `paths:src/main.rs` or `release:1.2.0`: versions do not compare or sort, and paths do not match by pattern.

An Issue that breaks its Project's Scheme, as one a Scheme change left without a field its Status now requires, says so: `tm show --json` gives its `violations`, each with a `rule` (`missing_field`, `missing_for_status`, `unfilled_template`, `uncarried_field` or `status_outside_workflow`) and the `field` and `status` it names, `tm list --json` and other lists give them on each Issue that has any, `tm show` prints a line for each, and a list line ends with how many ways it breaks the Scheme. The Issue stays editable.

### Fixed

The heartbeat a hook runs after each tool use no longer starts git to read `user.email` when the session holds no Claim, so it takes about a third of the time there, and `tm prime` reads the email while it opens the store rather than before. A session that holds a Claim still asks git whom it acts for, and says so when it cannot tell.

A store missing one of the tables `tm rebuild` makes again from the log is refused with the code `missing_table`, naming the table, and the fix `tm rebuild`, where it used to stop on a bare SQLite error. `tm rebuild` now runs on a store missing its table of logged operations that did not apply, which every other command reads first and so could not repair.

With `GIT_TRACE` set, an error that quotes git, such as the one saying no one can be named, no longer carries git's trace lines. Every git process tm starts now runs the same way, without git's optional locks and without its trace variables.

`tm prime` asks git what this checkout changes faster when another session holds a Path Claim: git's status now runs alongside the default-branch lookup, and without an `origin/HEAD` that lookup takes one git process instead of two. Measured on macOS in a repo without a remote, that `tm prime` went from 58 ms to 45 ms.

`tm prime` takes about half the time it did on a Workspace of 10,000 Issues, and `tm ready` and `tm next` read the ready queue faster too: each ready Issue's open blockers are looked up by the Issue, rather than by first listing every open Issue, and prime no longer reads what each ready Issue unblocks or builds every ready Issue to show its first few. What each shows is unchanged.

`tm remember` calls its argument `<FACT>` in its help, as the glossary words a memory, and a blank one is refused with "the fact is blank". A fact piped on stdin that cannot be read now names the field `body`, as a blank one already did, where it said `insight`.

After `tm import` restored an export from a machine whose clock ran more than five minutes ahead, an edit to a restored field reported success but the old value stayed until this machine's clock caught up. Edits now take effect at once. A store already restored from such an export keeps the problem until then. An export with an operation whose clock is at its limit is refused at its line, since nothing written after it could take effect.

`tm start` and `tm next` suggest a branch name sooner: the two git reads that tell whether this repository's branches are named `word/…` now run together. Measured on macOS in a repo with an `origin` remote, `tm start` went from 66 ms to 59 ms.

`tm tui` keeps what it used to drop: a failure to start prints the warnings read before it, such as logged operations that did not apply; a screen that cannot be read says the command that fixes it when the CLI gives one; and an unread count that cannot be read is a warning rather than no count.

`tm tui` shows a write's or undo's warnings on the warning row, ahead of the store's, instead of after the result: a long refusal on a narrow terminal, or a reason over two lines, no longer cuts the warning off or hides it. A write no longer repeats the store's warnings, which the row reads afresh, so a count such as the logged operations that did not apply is never out of date.

## 0.6.0 (2026-11-14)

### Added

`TM_LOG` traces what a command did, for working out a slow or surprising run: set it to a filter such as `debug`, `tm_store=debug` or `tm::init=trace`, in `RUST_LOG`'s form, and each command appends timed lines to `logs/tm.log` under tm's home (`~/.tm`, or `TM_HOME`), never to the terminal, so a command's output and the TUI are unchanged. It covers each command, each write and how long it waited for the store's lock, replays and what they set aside, Claim renewals and git calls. The log is set aside as `tm.log.1` once it passes 10 MB. A part of the filter tm cannot read is left out with a warning, and one that names nothing tm traces, such as a misspelled `debgu`, is warned about; warnings go to stderr in text mode and into the first document's `warnings` under `--json`, except in `tm export`'s records, which are not a document. Unset or `off`, nothing is traced.

### Fixed

`tm tui` shows the warnings a refused write or undo carries, as it does for one that lands, such as logged operations that did not apply, or a Snapshot not published when the write landed before a later step failed; before, the status line said only why it was refused.

## 0.5.0 (2026-11-13)

### Added

`@mentions` resolve when text is saved: comments and their edits, descriptions, questions, answers, withdrawals and handoff notes store each `@word` that names a known Actor (a person's email, its local part or a word of their name, or an Agent's name) as a token, and `tm show`, `tm history`, `tm prime` and `tm tui` print it as `@` and the Actor's name. When a word names several, a person at a terminal picks one; an Agent, a pipe and `--json` are refused with each candidate as it can be written. `tm show --json` keeps the stored text and lists the mentions apart.

A mention now notifies whom it names: `tm notifications` lists your unread Notifications, newest first, with the Issue, who wrote it, where and the line that mentions you (`--all` adds the read ones), and `tm notifications read ID`, or `all`, marks them read, which `tm undo` reverts; until then `tm prime` counts the session's unread ones and shows the newest. An edit notifies only for the mentions it adds, an import notifies no one, and an Agent's Notifications reach every session of it writing for the same human. Reading one never changes its Issue. A `tm` older than this release cannot read a Workspace once it holds a person's name, a read mark or a record of a write past a Claim, so upgrade every `tm` that shares one.

A write past another session's Claim, a person's or a forced one to its Status or description, is now recorded with the write and notifies the Agent holding it: `tm notifications` and `tm tui` show `jace in your Claim, 2m ago: wrote status while you held it`, `tm prime` shows `jace on TM-1: wrote status while you held it`, and `tm history` shows `wrote status past claude's Claim`. A finishing move or `tm git scan` that releases the Claim notifies no one.

`tm ready`, `tm prime`'s ready queue and `tm tui`'s Ready screen show the Project the directory maps to, as `tm next` already took from; what an Issue unblocks may still be in any Project. Where the directory maps to no Project in the Workspace, `tm ready` and `tm prime` show every Project's queue and warn why, and that a `TM_SHORTLIST` binding goes unused.

A person's write now records their name from git's `user.name` beside their email, once and again only when it changes in that Replica, as a record of its own (ADR 0019); `tm undo` still undoes their write, not the name. Mentions show it. Under `TM_ACTOR`, or as an Agent, nothing is recorded, since git's name is then someone else's.

`tm setup claude` writes tm's hooks to `.claude/settings.local.json` by default, your own settings kept out of commits, so contributors without tm are not given hooks that fail. At a terminal it asks which file, local first; `--shared` writes `.claude/settings.json` for everyone who clones the repo. Hooks already in a file stay there: a rerun updates them in place and `--undo` removes them from each file that holds them, so nothing moves for an existing install. Each Claude Code hook now starts with `command -v tm >/dev/null || exit 0`, so a clone without tm runs it silently, and the Bash hook gets a 10-second timeout. Where git does not ignore the local file, setup says so.

In `tm tui`, `b` opens the Board: a column per Workflow Status with its count, done and cancelled shown only after `a`. `h` and `l` change column, `j` and `k` move within one, and columns that do not fit scroll into view, the edge columns saying how many are hidden. `H` and `L` move the Issue to the Status beside its own, through `tm move` as you, and the cursor follows it; `s` picks any Status its Workflow has. A write is refused like the CLI's when someone changed the Issue since it was read, and `u` undoes this session's writes. Enter opens the Issue.

`tm tui` opens the terminal screens over this directory's Project, showing its name, the keys (`q` or Ctrl-C to quit, `?` to show them, Esc to hide them) and when another process last wrote. The terminal is restored when it quits, fails, panics, or is sent SIGTERM or SIGINT, which end it with 128 plus the signal's number; a second such signal ends it at once. Without a terminal it refuses with `not_a_terminal`.

In `tm tui`, an opened Issue takes the keys Triage does: `s` moves it to one of the Statuses `tm show` lists under "moves to", `p` sets its priority, `A` assigns it (`@me` first, or a name typed), and `u` undoes this session's last write. Each write is the one `tm move`, `tm edit` or `tm undo` makes, refused if the Issue changed since it was read. `c` opens `$VISUAL`, else `$EDITOR`, else `vi`, on an empty file and adds what you save as a comment, as `tm comment` does; saving nothing writes nothing. Ctrl-Z, or a SIGTSTP from elsewhere, hands the terminal back and stops `tm tui` until `fg`, which redraws it; after a SIGSTOP it takes the terminal back on resume. Where no shell could bring it back, as in `exec tm tui` or `tmux new-window 'tm tui'`, Ctrl-Z does nothing and says so. Its Claim reads as `tm show` words it: one with no expiry, one handed on and not yet taken, and one that lapsed, which any Agent may take unless the Issue is archived.

In `tm tui`, Enter opens the selected Issue, read again whenever another process writes. `j`/`k`, the arrows, `g`/`G`, Home/End and the page keys scroll it, and `q`, Esc or Backspace go back to the list, which keeps its place. An Issue that can no longer be shown says why in place.

`tm tui` lists the Project's open Issues, most recently updated first, as `tm list` does: Key, status, priority and title, with the count in the header, read again whenever another process writes, a sandboxed Snapshot reopened when a publish replaces it. `/` types a filter in `tm list`'s language (Enter applies it, Esc drops it, a bad one says why, `@me` as `tm list` reads it), `a` switches between open work and every status, and `j`/`k`, the arrows, `g`/`G`, Home/End and the page keys move the selection, which stays on its Issue across a read. Stored text is shown escaped, as the CLI prints it.

In `tm tui`, an Issue opens laid out rather than as `tm show`'s text: its title, then Status, type, priority, the people and its Claim beside their labels, its description and every comment rendered as Markdown (a `tm ask` question, its answer and an edit marked as `tm show` marks them), and its five latest writes with how many more `tm history` holds. Its parent, children (archived ones marked) and Links sit in a Related pane, beside the text on a wide terminal and below it on a narrow one; Tab and Shift-Tab (or `n` and `N`) move between them and Enter opens one, so you can walk from a story to its epic and back with `q`. Triage's preview beside the queue shows the selected Issue laid out the same way. The screen reads what `tm show --comments all --json` and `tm history --json` report, so it shows what the CLI does.

The filter language takes `project:`, a Project's key (current or retired, without case) or its id; a key or id no Project has fails with `not_found`. `tm tui`'s list, Triage and Board read only the Project the directory maps to, and a list filter naming `project:` reads that instead.

`tm tui` counts your unread Notifications on every screen, and `m` lists them, newest first: Enter opens the Issue, `r` marks one read and `R` every one, which `u` reverts. A comment written there that mentions several Actors with one `@word`, such as `@kim`, now asks which is meant in a picker, or leaves it as text, rather than being refused; Esc keeps the comment unwritten.

In `tm tui`, `r` opens the ready queue as `tm ready` prints it: the session's Short-lists, then the Issues that can start, each with what it unblocks and the Short-list it is on, read again whenever another process writes. A warning `tm ready` would print, such as no identity to find the Short-lists by, leads the screen. `j`/`k` and the page keys scroll it, and `q` or Esc go back to the list.

In `tm tui`, `t` opens Triage: the Issues in a triage Status, the selected one shown beside the queue on a wide terminal and below it on a narrow one, each moved, prioritized or assigned with one key. `s`, `p` and `A` open a picker you can type into to narrow, with you first when assigning and a name no one holds yet taken as typed. Space marks Issues so the next action takes them all. Each write goes through `tm move` or `tm edit` as you, refused like the CLI's when someone changed the Issue since it was read. A line at the bottom says what happened, with the CLI's warnings, until the next key; the cursor goes on to the next Issue, and an Issue whose write was refused stays marked. `u` undoes this session's writes, newest first, as `tm undo` does, and keeps a refused undo for another try. The top line names the screens open, and the `?` keys list the open screen's own keys.

Views: saved filters and layouts kept in the repo file as `[[views]]` tables, each with a `name`, a `filter`, a `layout` of `list` or `board`, an optional `project`, and for a Board optional `[[views.columns]]` (a `status` and its own `filter`) and `[views.swimlanes]` (a `field` and its own `filter`). In `tm tui`, `v` lists the Project's Views and Enter opens one; a board View shows its own columns and bands its cards into swimlanes by the field's value. `e` edits a View in `$EDITOR`, `n` adds one and `d` removes one; each is shown as a diff of the repo file and written only on `y`, with the rest of the file kept as written. An Agent or a read-only Snapshot sees the Views but cannot change them.

`tm list`, `tm ready` and `tm claims` take `--watch`: each prints its result, then again whenever another process writes or a held Claim lapses, until interrupted; `tm tui`'s screens read again the same way. Text marks each result after the first with the time it was read; `--json` prints one document per line, and nothing on stderr. A busy store, at the start or later, is tried again at the next poll; any other error ends the watch, and so does the first print after the reader closes the pipe.

### Fixed

The edit hook and `tm ready` no longer run git to read `user.email` when an Agent runs them, since they tell Agents apart by name and session; each was measured about twice as fast.

A Claim handed to an Agent that runs in no session now warns it before an edit and in `tm prime` until it takes the Claim up, as a handed Claim warns every other session.

`--json` is offered only where a command honors it. `tm tui` and `tm hook` do not list it in their help; `tm tui --json` is a usage error (exit 2) with fix `tm list --json`, and a `tm hook` whose arguments fail to parse prints clap's error as text on stderr, where the harness looks, even under `--json` or `TM_JSON=1`. A JSON usage error names what clap lists, such as the missing arguments, and carries clap's hint under `tip`. `tm next --peek` refuses `--paths`, as it refuses `--for` and `--no-expiry`, and `tm --version --json` answers under `data.version`, not `data.help`. The edit hook says when its input has no `tool_input`, rather than listing nothing.

Errors whose `fix` was advice now give a command to run, or no fix. A shared Short-list name gives `tm shortlist --all --json` (or, on import, `tm shortlist edit '<id>' --name '<name>'`), a full Short-list `tm shortlist edit <name> --size '<size>'`, a `TM_SHORTLIST` naming no list the command that ran with `TM_SHORTLIST='<name>'` before it, such as `TM_SHORTLIST='<name>' tm next --peek`, and `tm tui` without a terminal `tm list`. An Issue not on a Short-list gives `tm shortlist add '<list>' '<key>'`. A store this process may not write, a missing Snapshot, a Snapshot from an older tm, and a line tm cannot rebuild with `--set` carry no fix; their message says what to do. The `retry` and `upgrade tm` fixes are unchanged.

`tm git scan` no longer closes a new Issue because an old commit names an imported tracker's id that spells its Key, such as beads' `cpl-482` for `CPL-482`. A word that spells a Key but is exactly the id one Issue was imported from names that Issue, and a Closes line in a commit written before the Project or the Issue it would name is skipped without a warning.

Opening a Workspace's store no longer takes the write lock to check the Workspace id it already holds, so a read such as `tm list` no longer waits on, or fails behind, another process's write.

`tm tui` shows the warnings every command prints on stderr, such as logged operations that did not apply in full or the Snapshot it reads from and when that was published, in a row above the footer on every screen. The row is read again with the screen, so it clears once the cause is fixed.

## 0.4.1 (2026-11-05)

### Fixed

Publishes the 0.4.0 changes: 0.4.0's release built nothing for Apple silicon Macs, as its runner had been retired, so no binaries or Homebrew formula went out. 0.4.1 is the same tm, released.

## 0.4.0 (2026-11-05)

### Added

An Agent that reaches a decision only its human can make runs `tm ask KEY "question"` and takes other work: the question joins the Issue's comments, `waiting_on` names its human, the Issue leaves the ready queue, and the Agent's Claim is kept for it. `tm prime` lists what waits on the session's human, telling an Agent's session to bring the questions to them, and `tm answer KEY "reply"` records the reply; the asking Agent then resumes with `tm start`. A person asks someone with `--of`. Finishing an Issue clears its wait. Issue records in an export carry no wait, and a record import refuses `waiting_on`. The store rebuilds its projection once on first open.

`tm ask KEY "question" --option A --option B` offers two or more likely replies, worded rather than numbered, shown numbered in `tm show` and `tm prime` and listed in their JSON. `tm answer KEY 2` or `tm answer KEY b` picks one, reported as `choice` in `tm answer`, `tm show` and the asking Agent's `tm prime`; a number that picks no option is refused, and any other reply is taken as written. At a person's terminal, `tm answer KEY` asks for the reply and a bare `tm answer` walks each question waiting on you, a blank line passing one over; an Agent, anyone not at a terminal, and `--json` are refused rather than left waiting. `tm withdraw KEY "why"` lets the asker settle its own question: the Issue waits on no one, the Claim stays kept for the asking Agent, and its next `tm prime` says the question was withdrawn.

`tm comment KEY --edit ID "<text>"` corrects a comment you wrote, or the one an Agent wrote for you; `--edit last` corrects your own latest on the Issue. `tm show` prints each comment's id and marks an edited one, JSON gives `edited_utc_ms`, search finds the new words, `tm history` keeps the earlier text, and `tm undo` restores it. Questions, answers and withdrawals are not edited, since their text decides what was chosen. The store rebuilds once on first open to index edits.

`tm edit KEY --append description=-` adds a paragraph to the end of a long text field after one blank line, so growing an Issue's plan no longer means rewriting it whole. It takes stdin like `--set`, refuses a field that is not long text, and is checked against the version it read like any other edit.

`title:word`, `description:word` and a Scheme text field (`notes:word`) search that field alone, matched as `text:` matches: by English stem, ignoring case and accents, with quoted phrases, comma lists for any of and `-` for none. Opening a store rebuilds its projection once to index Scheme text fields.

Ids from an import's source stay lookup aliases, so old commits and notes keep resolving: `tm show TREK-114` (or a beads id) finds the Issue imported from it, wherever a command takes an Issue, and `tm show CMT-243` shows the Issue holding that comment with the comment in view. `tm comment KEY --edit CMT-243` edits it, and `tm show` prints an imported comment's source id, such as `[CMT-243]`, with `source` in JSON.

`tm list` keeps to the open work when given a filter: `tm list priority:high` no longer lists done and cancelled Issues. A filter naming `status`, `category` or `archived` reaches every Status, and `--all` still lists everything.

`tm show` names the Statuses an Issue can move to, in a `moves to:` line after its Status and a `moves_to` list in JSON, each with its category, so finishing work needs no trip through `tm scheme show`. `tm move --help` gives `done` as an example Status and points at `tm show`.

Path Claims: `tm claim`, `tm start` and `tm next` take `--paths GLOB`, the files a Claim covers, from the repository root and repeatable, and any other session or sub-agent is warned before editing one. In Claude Code, `tm setup claude` adds a hook before Edit, MultiEdit, Write and NotebookEdit that tells the Agent, once per Claim and file, which Issue and session hold the file, by a path the Claim names or as already committed on its branch. It never blocks the edit, and when git cannot say, it tells that once, and again if it comes back. Run `tm setup claude` again to add the hook to an existing setup. `tm prime` lists other sessions' Path Claims on the files the checkout changes, as `path_claims` in JSON.

`tm show`, `tm claims`, `tm history` and JSON show a Claim's paths, with its branch in JSON. A handoff keeps them, and the Agent it goes to keeps them when it takes the Claim up; the session holding a Claim changes them by claiming it again with other paths.

`tm remember "fact"` keeps a durable fact about the Project, such as how the tests must run, and every session's `tm prime` shows the 10 most recently written with who wrote each and how long ago. Its key comes from its first words unless `--key` names one; an unnamed memory never replaces another, while `--key` replaces that memory's text and says whose it was. A memory that reads much like another names it, and one over 500 characters is refused. `tm memories` lists them, searches them by words or shows one by its key, and `tm forget KEY` drops one, which `tm undo` brings back. Memories go out with `tm export` and come in with a record import. The store rebuilds its projection once on first open.

`tm list` searches Issue text: a bare word or a quoted phrase matches Issues whose title, description or comments not retracted hold it, matching English word stems and ignoring case and accents (`tm list login timeouts`), and `text:` writes the same term explicitly (`-text:word` excludes it). The `bare_word` filter error is gone, since a bare word is now a search. Opening a store rebuilds its projection once to make the full-text index.

Every operation an Agent writes now records its session, and a Claim the git branch it was taken on. `tm show KEY` lists the sessions that worked the Issue, most recently active first, each with its branch, what it did and the command that resumes it (`cd DIR && claude -r ID` or `cd DIR && codex resume ID`), or that it ran on another machine; the directory comes from this machine only and is never exported. `tm list session:ID` finds the Issues a session wrote, taking a full id or its end as `tm history` shows it. `tm history` names each write's session; `tm prime` names the session's own id and gives the resume command under a question an Agent asked. A store from before gains the session column and rebuilds its projection once, when first opened.

`tm show` prints an Issue's latest 5 comments, from the question it waits on if that is older, and counts the earlier ones, so checking an Issue no longer reads its whole discussion; `--comments N` or `--comments all` shows more. JSON gives the count as `earlier_comments`, and commands that answer with the Issue, such as `tm start` and `tm move`, print it the same way.

`tm sessions` lists the most recently active Agent sessions, each with when it last wrote, the Issues it wrote and the command that resumes it, so a session you lost track of can be found without knowing an Issue it touched. `--limit` shows more than 10; `--json` gives each session's Issues as `tm list` does.

`tm import --from trekker .trekker/trekker.db` moves a Trekker project into tm, reading its database read-only since Trekker has no export. Epics, tasks and sub-tasks keep their parents, Statuses, priorities, tags as labels (a `bug` or `spike` tag also sets the type), comments and dependencies as `blocks` Links; `rank` and the audit log are counted as not kept.

### Fixed

A bare `tm scheme` prints the Scheme as `tm scheme show` does, `--json` included, rather than failing with its help.

`tm start`'s branch suggestion keeps a word with an apostrophe whole (`issues`, not `issue-s`), and where most of the repository's branches are named `word/…` it adds `fix/` for a bug and `feat/` for any other type.

`tm guide` says that where tm is a mise shim, a new worktree whose mise config needs trust stops tm's hooks from starting tm until a person runs `mise trust` there.

`tm import --from trekker` decodes the HTML entities an Agent wrote into a task's title or description (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`, `&#x27;`), so `Build &amp; Run` arrives as `Build & Run`; any other `&` is kept. `tm create` and `tm edit` warn when a title or description they are given holds one of those entities, and store it as written.

`tm list --help` and `tm guide` name `no:parent`, which lists the Issues under no parent, and the `has:FIELD` and `no:FIELD` filters it belongs to.

When a question waiting on you was asked from a Claude session, tm prime ends its waiting section with the note that Claude deletes sessions unused for 30 days, as tm show does.

A value written as one word in angle brackets, such as `<value>`, is refused as a placeholder to replace, in `--set`, `--append`, `--title`, `--label`, `TM_AGENT`, `TM_ACTOR` and `TM_SESSION`. tm's fixes now quote their placeholders, so a fix pasted unchanged fails with that error instead of the shell reading `<value>` as a redirect that could read or overwrite a file.

`tm --help` lists commands under headings by use (Everyday, History and undo, Agent work, Memories, Setup and data), each in one short line, so a person can scan it; the detail moved into each command's own `--help`, which says no less than before. `tm hook`, run only by the hooks `tm setup` writes, is left out of the list, and every argument now has a description.

`tm search WORDS` runs `tm list WORDS`, where it used to fail and suggest `tm start`, which would claim work.

`tm setup claude` names the warning before an edit to a file another session's Claim covers when it lists the hooks it added.

Every write publishes the Snapshot with SQLite's backup API instead of `VACUUM INTO`, about 30% faster (111 to 77 ms at 10,000 Issues on macOS). The Snapshot keeps its rollback-journal format, so a sandboxed reader can still open it read-only.

Editing a title or description updates its search index entry by lookup instead of scanning the index: a title edit at 100,000 Issues went from 73 to 45 ms, and writing 100,000 Issues in one batch from 1,408 to 79 s. Opening a store rebuilds its projection once.

## 0.3.0 (2026-10-30)

### Added

The filter language finds blocked work, with GitHub's names: `is:blocked` matches an open Issue an open Issue blocks, `is:blocking` one that blocks an open Issue, and `blocked-by:KEY` and `blocking:KEY` follow an Issue's `blocks` Links whatever their Statuses. `tm list` names the open Issues blocking each Issue it lists, as `[blocked by TM-1]` and a `blocked_by` list in JSON.

Field names in a filter read `-` as `_`, so `blocked-by:` works. A Scheme field can no longer be named `is`, `blocked_by` or `blocking`.

### Fixed

A field given to `tm edit`, `tm create` or `tm move` as its own flag, such as `tm edit TM-1 --priority low`, is refused with the command to run instead: `tm edit TM-1 --set priority=low`, or for `--status` beside only flags `tm move` takes, the `tm move` that changes it. clap's tip there pointed at `-- --priority`, which does not work.

`tm edit` given a field more than once, the Status included, says so; for the Status it used to point at a `tm move` that kept only the first value.

## 0.2.0 (2026-10-29)

### Added

`tm setup claude` names each Claude Code sub-agent in its tm commands, as `<agent_type>-<first 8 of agent_id>`, so parallel sub-agents' Claims and history are told apart. A sub-agent's Claims are released when it finishes, and the session's end releases its sub-agents' Claims with its own. Run `tm setup claude` again to add the new hooks; it rewrites the old session-end hook in place.

`tm setup codex` writes Codex's hooks to `.codex/hooks.json`. They prime each session, renew Claims after every tool use, and release the session's Claims when it ends. Codex runs them once the project is trusted and each hook is approved in `/hooks`; `tm setup codex --undo` removes them.

### Fixed

`tm setup`'s refusal to an Agent, and `tm init`'s without `--yes`, tell a person to run it from their own terminal, since a command run in the Agent's session, Claude Code's `!` included, counts as the Agent.

A `shortlist_name_shared` error carries `kind`, `name` and `count` whichever command raised it, and `tm shortlist` commands give the same fix as a filter: name the list by its id from `tm shortlist --all --json`. `tm import` refused this way says to rename one of the lists with `tm shortlist edit`.

## 0.1.0 (2026-10-27)

### Added

First release of tm: a local-first issue tracker for one human and their AI agents, with a complete `--json` CLI. Install it with the shell installer attached to this release or `brew install oakoss/tap/tm`.

Until v1 the store's log format can change between releases without a version bump, so a tm of another version can misread a store rather than refuse it. Take a copy with `tm export` before upgrading.

Generated by oakum 0.22.0.
