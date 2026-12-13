---
tm-cli: minor
---

`tm doctor` lists the Issues that break their Project's Scheme, grouped by Project and rule: one line per Violation, such as `TM  todo requires area: TM-1, TM-2`, and `violations` in its JSON, each rule with its Project and the Keys of the Issues that break it. It checks the Projects the repo file maps, whose Scheme files the repo reads, and counts the Issues of other Projects as `unchecked`. It says `every Issue in TM fits its Scheme` when none break it. While the Scheme file cannot be read, the Issues cannot be, or the repo maps no Project the Workspace has, it checks none, says why, and in JSON gives `violations` as null with the reason in `not_checked`.
