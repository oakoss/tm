---
tm-cli: minor
---

A Gate holds an Issue back on something outside tm: a time, or a person's answer. `tm gate KEY --until WHEN` adds a timer, where WHEN is a duration such as `3d`, a date `YYYY-MM-DD` (its start, in local time) or an RFC 3339 time, and a time already past is refused. While it holds, the Issue leaves the ready queue, matches `is:blocked`, shows `[blocked by a Gate until …]` in `tm list` (and `gated_by` in its JSON), `tm next` and Short-lists pass it over as `gated`, and `tm start` refuses it with the command that lifts it. A timer is judged against the reader's clock, so nothing is written when it passes. `tm gate KEY --lift ID` lifts one by the end of its id, and `tm undo` puts it back. `tm show` lists an Issue's Gates and gives `gates` in its JSON, and `tm history` shows each one added and lifted.
