---
tm-cli: minor
---

A Scheme file's fields can be of type `issue_reference`, naming another Issue. `tm create`, `tm edit` and `tm move` take it by Key or id with `--set FIELD=KEY` and store the Issue's id; `tm show`, the change lines and `tm history` name it by Key, while `tm show --json` keeps the id under `fields` and names each such field's Issue by id and Key under `references`, as it does `parent`. An Issue that does not exist, or the Issue itself, is refused, and so is a blank value, with `tm edit` pointing at `--unset FIELD` to clear one. `tm export` writes it as the target's `tm:` source, and a record import writes it after every Issue in the file exists, as it does `parent`, so a record may name an Issue on a later line. A filter such as `found_in:TM-1` matches it by Key or id, as `parent:` does, and `has:` and `no:` work.
