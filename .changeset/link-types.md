---
tm-cli: minor
---

The Workspace's Scheme file defines Link types under `[link_types.<id>]`, each with an outward name, an inward name and a readiness: `blocks`, `waits_for_children`, `on_failure` or `none`. `tm link` and `tm unlink` take a defined type by its id or either name, `tm show`, `tm history` and `tm undo` name it, `tm scheme` lists every Link type, and a record export carrying one imports again; an import into a Workspace that lacks the type is refused, naming the `[link_types]` entry to add. A repo file's Project table refuses `link_types`, since a Link can join two Projects, and no name may mean two types.
