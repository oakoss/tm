---
tm-cli: minor
---

`tm init` offers a person at a terminal a Preset for a new repo: a Scheme and Views to start from, picked by number or name. Minimal has epics, tasks and bugs in Todo, In Progress, Done or Cancelled. Jira-style adds stories, sub-tasks, a Backlog and In Review, moves work one step at a time, sets which types go under which, starts bugs from a Steps, Expected and Actual template that must be filled in before work begins, and adds Board and Backlog Views. A Preset is written as config, `.config/tm/scheme.toml` and the Views in `.config/tm.toml`, shown before the yes that writes them and editable after. Enter keeps the built-in types and Statuses, and an Agent, a script, `--yes` or a repo that already has a Scheme file is offered none.

`tm move` to a Status category the Issue's Workflow has no Status in, such as `triage` under Minimal, lists the Statuses it does have, not an empty list.

`tm init` in a repo with a Scheme file git does not have yet lists it among the files to commit.
