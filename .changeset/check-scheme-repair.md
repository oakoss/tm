---
tm-cli: minor
---

`tm scheme check FILE` judges a repair while a Scheme file cannot be used, where it used to stop at the broken file's error. It shows that error, then what the repair does compared with the Scheme without the broken file, or the built-in Scheme when the other file needs it; `--json` gives the error as `broken` and the comparison as `compared_with`, `without_it` or `built_in`. A repair with a fault of its own is refused with that fault. When both files are broken the Workspace's is repaired first, judged without the repo's, which is named as next (`repair_next`), and a change to the other file is judged only when it mends the broken one. `--against REF` compares with a commit whose file was broken the same way. The error a broken Scheme file gives now names `tm scheme check` as its fix.

`tm scheme check` and `tm scheme edit` tell which Issues a Link holds back, and which cycles one closes, by the Statuses the change leaves finished. They went by the Scheme before it, or by the built-in Statuses while a file was broken, so a cycle could go unnamed. A Workspace change that breaks the repo's file is named in the error.
