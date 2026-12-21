---
tm-cli: minor
---

When a Status requires a description and an Issue holds only its type's Description template, tm now says so instead of calling the description missing. `tm move`, `tm start`, `tm create` and `tm git scan` name it as `description (still its type's Description template)`, and their fix pipes the text in with `--set description=-`; their `--json` marks the field `"unfilled": true`. The warning for a parent a child could not start says the same. `tm show`, `tm list`, `tm doctor` and `tm fix` report it under a new Violation rule, `unfilled_template`. Emptying such a description, or writing the template back, is not refused as a new Violation, and `tm fix` counts a description answered with its template as skipped, not fixed. A `-` value run at a terminal now says how to pipe one in.
