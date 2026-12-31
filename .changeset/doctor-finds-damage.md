---
tm-cli: patch
---

`tm doctor` finds damage to the store, which it used to pass: a record that does not match its hash or is gone from the log, and faults in the database file, even one too damaged to open. It names what is damaged, exits 1, and lists every backup with how many of the log's records it lacks and how many it holds that the log does not. Choosing one and restoring it is left to a person. Where it can read only the Snapshot, as in a sandbox, it now says the store was not checked and exits 1. `--json` gains `damaged`, `file_faults`, `store_checked` and `backups`. `tm export` refuses a log with a damaged record instead of writing it out, and a damaged index no longer makes it write a file `tm import` refuses. Errors from a damaged store name `tm doctor`.
