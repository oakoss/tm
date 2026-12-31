---
tm-cli: patch
---

`tm export --dated` no longer replaces today's backup when that one holds records the log has since lost, as after restoring an older backup. It keeps the earlier file as `<date>-kept.jsonl` beside the new one and says so. A backup from today that it cannot read is kept the same way.
