---
tm-cli: minor
---

A question `tm ask` writes is now a human Gate naming who answers, so an Issue waiting on an answer also matches `is:blocked` and shows `[blocked by a Gate on kim's answer]` in `tm list`; `tm show` gives the Gate in `gates`, and `tm history` shows it added and lifted. `waiting_on` reads that Gate, so `tm ask`, `tm answer`, `tm withdraw`, `waiting_on:` filters and the ready queue behave as before. `tm gate --lift` refuses a question's Gate, which only an answer or withdrawal settles, and finishing the Issue still clears the wait. A wait written before Gates, as `waiting_on` alone, still waits and is answered the same way.
