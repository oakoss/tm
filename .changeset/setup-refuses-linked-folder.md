---
tm-cli: patch
---

`tm setup claude` and `tm setup codex`, with `--undo` too, leave a settings file alone when its `.claude` or `.codex` folder is a symlink, and name the real file to change. They used to write or delete the file the link led to, while the diff showed a path inside the repo. An undo that deletes a file now ends with "Deleted", as its question does.
