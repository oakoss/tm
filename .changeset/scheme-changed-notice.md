---
tm-cli: minor
---

A Scheme change tm never saw, by a pull, a branch switch or a hand edit, is now told once, when the next command whose output someone reads opens the Workspace: "the Scheme changed since tm last read it here: N new Violations on M Issues; tm doctor lists them". Each repo directory keeps its own record in the Workspace, so worktrees on different branches do not warn each other. A first read, a change that leaves the resolved Scheme the same (such as a comment), a hook, `tm heartbeat`, the TUI and a watch tell nothing, and `tm scheme edit` records what it writes for the repo directory it ran in; other directories are told on their next read, since its preview checked only that repo's Issues. A repo that maps no Project the Workspace has is told why on each command until it does, then told the change. `tm export --dated` now gives the warnings every other command gives, and `tm doctor` gives the notice.
