---
tm-cli: patch
---

After `tm import` restored an export from a machine whose clock ran more than five minutes ahead, an edit to a restored field reported success but the old value stayed until this machine's clock caught up. Edits now take effect at once. A store already restored from such an export keeps the problem until then. An export with an operation whose clock is at its limit is refused at its line, since nothing written after it could take effect.
