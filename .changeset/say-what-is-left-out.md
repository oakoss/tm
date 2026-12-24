---
tm-cli: minor
---

Messages that misled or left something out:

- `tm export` records how many operations and Issues it holds, and `tm import` refuses a file holding another number, which was cut short. A file from an older tm has no counts, so importing it warns that tm cannot tell. To import part of an export with `--records`, remove its header line.
- `tm import` of an older export of the same Workspace says how many newer operations the Workspace holds and exits 0, where it was refused. A refusal now gives how many of the export's operations are `missing`.
- An open Issue under a finished parent is offered `tm edit KEY --no-parent` beside reopening the parent, in `data.next` too.
- `tm next` says how many Issues are snoozed when it finds nothing to take, as `tm ready` does.
- `tm import --records` says that it leaves Gates out.
- `tm setup codex` says that its file is shared once committed, and no longer says to commit it where git ignores it.
- A write whose hint about its parent cannot be worked out reports the write and a warning, where it reported a failure.
