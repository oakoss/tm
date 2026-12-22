---
tm-cli: minor
---

`tm import --from beads`, `--from trekker` and the beads import `tm init` offers no longer refuse an Issue whose type the Scheme lacks, such as a beads feature, which tm reads as a story, under a Scheme without stories. It becomes a task, or without that type the Scheme's first one other than epic, and keeps its original type as a `beads-type:` or `trekker-type:` label. Under the built-in Scheme nothing changes.
