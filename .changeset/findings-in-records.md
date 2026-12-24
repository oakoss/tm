---
tm-cli: minor
---

`tm import --records` brings a tm export's Findings with it: each with the Issue it is on, how it was settled, and who added and settled it and when. Importing again writes nothing, and a Finding settled in tm since keeps its state.
