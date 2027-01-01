---
tm-cli: patch
---

`tm setup claude --undo` says which files it will delete. Undoing tm's hooks in both settings files asked only to "Remove tm's hooks from" them, even when that deleted one or both, as it does a file left with nothing else in it. The question now says "Delete" for a file that goes and "Remove tm's hooks from" for one that stays, for one file as for two, and the diff above it, `--json`'s too, shows a deleted file as `git diff` does, with `+++ /dev/null`.
