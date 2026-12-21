---
tm-cli: minor
---

`tm export`'s issue records now carry each Issue's Checks (id, text and whether done), and `tm import --records` brings them back, so a record export and re-import keeps them. A Check's text is trimmed as `tm check` trims it. A re-import adds a new Check, compares a held one's text and done three ways as it does fields, reporting a conflict when both sides changed it, removes one gone from the source and restores one that comes back, leaving a Check tm removed or restored as tm left it. A repeated or blank Check id, or a blank Check text, in a record is refused before anything is written, and in this Workspace's own export a Check id naming no Check on the Issue is refused.
