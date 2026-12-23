---
tm-cli: minor
---

A Scheme file can give a Project's Definition of Done, `definition_of_done = ["Tests pass", "Docs updated"]`: every new Issue starts with those Checks, written in its create after its type's Description template, so one `tm undo` takes them with it. The Workspace's list applies to each Project until a Project's tables in the repo's Scheme give their own, `[]` included. A blank or repeated Check is refused at its line. `tm scheme show` lists the Definition of Done, with `definition_of_done` in its JSON. An older tm does not read Scheme files, so an Issue it creates starts without these Checks.
