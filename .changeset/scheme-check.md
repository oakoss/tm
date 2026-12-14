---
tm-cli: minor
---

`tm scheme check FILE` shows what a Scheme change would do before it takes effect. It judges every Issue of the Projects this repo maps under the Scheme now and with FILE in place of the Workspace's Scheme file, or the repo's when FILE has a `projects` table, and lists how many Issues it makes non-conforming, by rule the Violations it adds and mends, the fields it drops that Issues hold values for, and the types and Statuses it removes that Issues are in. `tm scheme check --against REF` compares the repo's Scheme file at a git commit, such as `main`, with the working tree's, to see what a branch's Scheme change does before it merges. It writes nothing.
