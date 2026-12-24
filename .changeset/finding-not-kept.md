---
tm-cli: patch
---

`tm finding add` names what it did not keep when tm already holds the Finding, such as a new Issue or severity, and `--json` lists the fields as `not_kept`. What a Finding holds is fixed when it is added; only its state changes.
