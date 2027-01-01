---
tm-cli: patch
---

`tm git scan` says when git cannot read a main or master branch, local or on origin, because its ref is damaged. It used to read another branch without a word, so a finished Issue could stay open with no reason given. When no branch is left to read, the error names the damaged one.
