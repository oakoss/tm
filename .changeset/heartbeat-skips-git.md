---
tm-cli: patch
---

`tm heartbeat`, which the hooks run after every tool use, no longer starts git or takes the write lock while none of the session's Claims is due for renewal and none was taken over. An identity it cannot resolve is told when a Claim comes due or was taken over; a Claim with no expiry never comes due.
