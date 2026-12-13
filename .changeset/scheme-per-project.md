---
tm-cli: minor
---

A command run in one Project's directory checks and shows another Project's Issue by that Project's own Scheme: the repo file's tables for it when the repo maps it, else the Workspace's. `tm edit`, `tm move`, `tm show`, `tm history`, `tm export`, imports and the TUI's moves no longer refuse a field only the other Project defines, or read its values by the wrong type. In a filter, field and Status names are still checked against the directory's Scheme, while `category:`, `is:` and the open-work default place each Issue by its own Project's Workflows, so `tm ready` sees a blocker in another Project's done Status as finished.
