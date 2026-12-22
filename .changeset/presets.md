---
tm-cli: minor
---

`tm init` offers a person at a terminal a Preset, a Scheme and Views to start from, picked by number or name, in a new repo or one that already uses tm. Minimal has epics, tasks and bugs in Todo, In Progress, Done or Cancelled. Jira-style adds stories, sub-tasks, a Backlog and In Review, moves work one step at a time, sets which types go under which, starts bugs from a Steps, Expected and Actual template that must be filled in before work begins, and adds Board and Backlog Views. A Preset is written as config, `.config/tm/scheme.toml` and the Views in `.config/tm.toml`, shown before the yes that writes them and editable after. Enter keeps the types and Statuses there are. A repo that already has a Scheme file is offered none; an Agent, a script and `--yes` install none and are told how a person chooses one.

In a repo that already uses tm, the offer also shows what the Preset would do to its Issues, as `tm scheme check` does. A View whose name is already taken is left out, as is a Preset the Workspace's Scheme file does not fit, each saying why.

`tm move` to a Status category the Issue's Workflow has no Status in, such as `triage` under Minimal, lists the Statuses it does have, not an empty list.

`tm init` in a repo with a Scheme file git does not have yet lists it among the files to commit.

Adding or editing a View, from `tm init` or `tm tui`, keeps a repo file's Windows line endings rather than rewriting every line.
