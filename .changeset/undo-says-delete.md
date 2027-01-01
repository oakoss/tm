---
tm-cli: patch
---

`tm setup claude --undo` says which files it will delete. Undoing tm's hooks in both settings files asked only to "Remove tm's hooks from" them, even when that deleted one or both, as it does a file left with nothing else in it. The question now names a file to delete apart from one to edit, and the diff above it, `--json`'s too, shows a deleted file as `git diff` does, with `+++ /dev/null`.
