---
tm-cli: minor
---

Five messages no longer mislead or leave something out:

- `tm import` of an older export of the same Workspace says how many newer operations the Workspace holds and exits 0, where it was refused. A refusal now gives how many of the export's operations are `missing`.
- An open Issue under a finished parent is offered `tm edit KEY --no-parent` beside reopening the parent, in `data.next` too.
- `tm next` says how many Issues are snoozed when it finds nothing to take, as `tm ready` does.
- `tm import --records` says that it leaves Gates out.
- `tm setup codex` says that its file is shared once committed, and no longer says to commit it where git ignores it.
