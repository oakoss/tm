---
tm-cli: patch
---

`tm prime` takes about half the time it did on a Workspace of 10,000 Issues, and `tm ready` and `tm next` read the ready queue faster too: each ready Issue's open blockers are looked up by the Issue, rather than by first listing every open Issue, and prime no longer reads what each ready Issue unblocks or builds every ready Issue to show its first few. What each shows is unchanged.
