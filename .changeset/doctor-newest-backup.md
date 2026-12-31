---
tm-cli: minor
---

`tm doctor` on a healthy store gives the date of the newest backup and whether it can be read, and names any backups `tm export --dated` kept from being replaced. It warns when that backup cannot be read, and how to write a fresh one, and when it holds records the store does not, as after the store lost its last writes or an older backup was restored. Neither changes its exit code. `--json` gains `newest_backup` and `kept_backups`.
