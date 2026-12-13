---
tm-cli: minor
---

A person at a terminal whose `tm create`, `tm move` or `tm start` lacks a field the Status requires is asked for each, with its allowed values, and the command goes on with the answers; `tm start` writes them as their own edit first. A blank answer or end of input stops with the refusal as before. An Agent, a pipe and `--json` still get `missing_fields` with its fix.
