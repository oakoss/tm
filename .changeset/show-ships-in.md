---
tm-cli: minor
---

`tm show KEY --dev` says which Release each merged commit shipped in, such as `ships in review-cycle@0.53.0`, or that it is not released yet, in a repo that uses oakum bump files. It reads the bump files the commit added and the repo's tags (`name@1.2.3`, `name/v1.2.3`, `name-v1.2.3`, or `v1.2.3` where no tag names the Component), with nothing to configure. A commit with no bump file is told as such, since it may still have changed what ships. `--json` has it as `ships` on each commit.
