---
tm-cli: minor
---

An Issue under a parent whose type its own type does not list, as a Scheme change, an import or `tm undo` can leave, now breaks a rule of its own. `tm doctor`, `tm show`, `tm list` and the other lists of Issues report it, `tm scheme check` and the Presets `tm init` offers count the Issues a change would leave so, and `violations` in JSON gains the rule `parent_type`, with the `type` and `parent_type` that do not go together. `tm fix` asks for another parent, for a type that fits under the parent it has, or for `-` to clear the parent; an Agent gets the command for each, with the types it may take. The Issue stays editable, and no write is refused that was not before. Where a Scheme file already lists parent types, `tm doctor` may list Issues it did not before upgrading.

`tm fix` no longer counts as skipped a Violation that a later answer mended.
