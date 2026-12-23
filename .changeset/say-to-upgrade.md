---
tm-cli: patch
---

A Workspace or an export holding something a newer `tm` wrote now answers `upgrade_required` and says to upgrade, where it used to stop with a parse error that read as damage. Releases up to 0.7.0 keep the old error, which they give on a Workspace holding a Finding.
