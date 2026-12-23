---
tm-cli: minor
---

An Issue that breaks its Project's Scheme, as one a Scheme change left without a field its Status now requires, says so: `tm show --json` gives its `violations`, each with a `rule` (`missing_field`, `missing_for_status`, `unfilled_template`, `uncarried_field` or `status_outside_workflow`) and the `field` and `status` it names, `tm list --json` and other lists give them on each Issue that has any, `tm show` prints a line for each, and a list line ends with how many ways it breaks the Scheme. The Issue stays editable.
