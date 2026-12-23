---
tm-cli: minor
---

`tm doctor` exits 1 when a logged operation did not apply, the store cannot read its Issues or a Scheme file cannot be used, where it always exited 0, so a script or CI can gate on it. `tm doctor --strict` also exits 1 when an Issue breaks its Scheme, or when no Issue could be checked. The report prints either way, and `--json` still gives it as `data`, where the new `healthy` says whether it passed. Lost Claims never count.
