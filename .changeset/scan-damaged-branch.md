---
tm-cli: patch
---

`tm git scan` says when it may have read the wrong branch because git cannot read a damaged `main` or `master`, local or on origin, or because `origin/HEAD` points at a branch that is damaged or gone. It used to read another branch without a word, so a finished Issue could stay open with no reason given. `tm show --dev` says so too, and so do `tm prime` and the edit hook when they check Path Claims. When no branch is left to read, the error names each damaged one, and says how to repair origin's when only those are damaged. The advice for an origin never fetched now fetches first; `git remote set-head` alone failed there.
