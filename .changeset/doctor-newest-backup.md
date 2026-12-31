---
tm-cli: minor
---

`tm doctor` on a healthy store gives the date of the newest backup and whether it can be read, and names any backups `tm export --dated` kept from being replaced. A backup that cannot be read is a warning that says how to write a fresh one; doctor still exits 0. `--json` gains `newest_backup` and `kept_backups`.
