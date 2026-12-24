---
tm-cli: minor
---

`tm create`, `tm edit` and `tm move` take a field as its own flag: `--priority low` means `--set priority=low`. An Issue's Status still changes with `tm move`, which `tm edit --status` names.
