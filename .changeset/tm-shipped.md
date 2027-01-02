---
tm-cli: minor
---

`tm shipped` lists the Issues merged and not released yet, by Component, each with the level its bump files ask for and its pull requests. `tm shipped v0.9.0`, or `tm shipped review-cycle@0.53.0`, lists the Issues in that Release. Issues that ask for no version bump are counted apart, so no merged Issue is left out, and a name that is no Release is answered with the nearest ones.

`tm show KEY --dev` and `tm shipped` count a change as released by the first Release that used its bump file up, and a repo that moves from `v1.2.3` tags to `name@1.2.3` ones keeps the plain tag for what that shipped.
