---
tm-cli: patch
---

`tm findings --json` and `tm memories --json` give as `total` how many matched, as `tm list` does, and as `held` how many there are to filter: a Project's, an Issue's with `--issue`, or this repo's with `--path`. `total` was the number held, so a Project whose Findings are all settled read as having open ones. `tm findings --state all` no longer advises `--state all` when nothing matches.
