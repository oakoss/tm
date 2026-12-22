---
tm-cli: minor
---

`tm init` in a repo that already uses tm, and has no Scheme file, offers a person at a terminal the Minimal and Jira-style Presets too. It shows the files it would write and what the Preset would do to the repo's Issues, as `tm scheme check` does, and writes only on a yes. A View whose name is already taken is left out, as is a Preset the Workspace's Scheme file does not fit, each saying why. An Agent, a script and `--yes` are told how a person chooses a Preset.

Adding or editing a View, from `tm init` or `tm tui`, keeps a repo file's Windows line endings rather than rewriting every line.
