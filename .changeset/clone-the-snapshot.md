---
tm-cli: patch
---

On macOS a write clones the store for the read-only Snapshot instead of copying it, so its time no longer grows with the Workspace: on 10,000 Issues, `tm comment` takes about a third of the time it did. Where a clone is not possible the store is copied as before. A write no longer warns that the Snapshot was not updated when it was and only the checkpoint after it failed.
