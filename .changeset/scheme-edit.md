---
tm-cli: minor
---

`tm scheme edit` opens the repo's Scheme file in your editor, or the Workspace's with `--workspace`; a file that does not exist yet opens on a commented example, and quitting without a change writes nothing. When you save, it shows the diff and what `tm scheme check` reports for the change, and writes the file only when you answer yes. A Scheme that does not parse is refused at its line, and a file changed by another hand while it was open is left alone; either way, and when you answer no, the edit is kept in its draft file. A Scheme file that no longer parses opens too, so it can be repaired, and its change is previewed against the Scheme without it, or the built-in Scheme when the other Scheme file needs it. An Agent, or any run that is not a person at a terminal, is refused before an editor opens and pointed at `tm scheme check FILE`.
