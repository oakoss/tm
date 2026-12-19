---
tm-cli: minor
---

An Issue can carry Checks, items ticked by hand that show its work is done. `tm check KEY TEXT` adds one (`-` reads it from stdin); `--edit ID TEXT` gives one new text, and `--tick`, `--untick` and `--remove` change one, each named by the end of its id. `tm show` lists them with how many are done, and gives `checks` in its JSON; `tm history` and `tm undo` cover each change. A live Claim protects them as it does the Status and description: another Agent session is refused unless it passes `--force`, and a person's change goes through with a warning.
