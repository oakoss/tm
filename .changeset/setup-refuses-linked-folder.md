---
tm-cli: patch
---

`tm setup claude` and `tm setup codex`, with `--undo` too, leave a settings file alone when its `.claude` or `.codex` folder is a symlink. They used to write or delete the file the link led to, while the diff showed a path inside the repo. The refusal, as for a settings file that is a symlink, now names the real file and lists the hooks of tm's to add or take out there by hand, and `tm init` no longer sends you to a setup that would refuse. An undo that deletes a file now ends with "Deleted", as its question does, and an undo says to commit the file only where git tracks it.
