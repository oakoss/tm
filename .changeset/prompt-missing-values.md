---
tm-cli: minor
---

A person at a terminal whose `tm create`, `tm move` or `tm start` lacks a field the Status requires is asked for each, with its allowed values, and the command goes on with the answers. Where the refusal's fix is an edit first, as for `tm start` or a `tm move` needing a field of several values, the answers are written as that one edit, then the command runs again. A blank answer or end of input stops with the refusal as before. An answer written as a placeholder such as `<value>`, or not among the field's allowed values, is refused and asked again. A field asked for once and still lacking ends the command with the refusal. An Agent, a pipe and `--json` still get `missing_fields` with its fix.
