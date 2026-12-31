---
tm-cli: minor
---

`tm show KEY --dev` lists the branches named for an Issue, and the commits with a `Closes` or `Refs` line for it, each with its date, subject and whether it is on the default branch yet. `--json` carries them as `dev`. It reads the local repository when asked, and says so when it cannot read all of it.
