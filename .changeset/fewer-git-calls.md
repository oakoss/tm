---
tm-cli: patch
---

The heartbeat a hook runs after each tool use no longer starts git to read `user.email` when the session holds no Claim, so it takes about a third of the time there, and `tm prime` reads the email while it opens the store rather than before. A session that holds a Claim still asks git whom it acts for, and says so when it cannot tell.
