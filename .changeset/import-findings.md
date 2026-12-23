---
tm-cli: minor
---

`tm import --findings FILE` adds a whole review's Findings at once, from JSONL any reviewer can write (`docs/specs/review-record.schema.json`). It is one batch, which `tm undo` with the batch it prints takes back, and the same review sent again writes nothing. A later review reopens a fixed Finding it raises again, and only a fix changes one rebutted, accepted or deferred. A records import stopped by something in the store no longer says to fix the file.
