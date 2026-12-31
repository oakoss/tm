# tm

A local-first issue tracker for one human and their AI agents. Jira-style planning for the human, a complete `--json` CLI for agents, and awareness of the code itself: the files an Issue touches, its branches and pull requests, the release it ships in, and what reviews found in it.

**Status:** Phases 1 to 5 of the [build plan](docs/contributing/build-plan.md) work: the store and CLI, Claims for agents, the TUI's first screens, custom Schemes, and links to commits and review findings. Releases come next, then the rest of the TUI and a web UI. This repo tracks its own work in `tm`.

## Install

On macOS or Linux, with Homebrew:

```sh
brew install oakoss/tap/tm
```

Homebrew 7 skips a third-party formula it does not trust when it upgrades; installing by the full name above trusts tm. If Homebrew prints `Skipping tm: tap formula is not trusted`, or `brew upgrade` stops upgrading tm, as after an install from before Homebrew 5.1.15, run `brew trust --formula oakoss/tap/tm` once.

Or run the shell installer attached to the [latest release](https://github.com/oakoss/tm/releases/latest), or build from source with `cargo install --locked --path crates/tm-cli`. Until v1 the store's format can change between releases; take a copy with `tm export` before upgrading.

## Backups

The first write of each day saves a backup in `~/.tm/exports`, and `tm doctor` says whether the newest one can be read. They sit on the same disk as your data, so have Time Machine or another backup cover `~/.tm`.

## More

- [Design](docs/specs/design.md): what `tm` does
- [Build plan](docs/contributing/build-plan.md): the order it is built in
- [Decisions](docs/decisions/): the hardest-to-reverse choices and why
- [Research](docs/research/): the trackers and storage engines examined on the way

Licensed under [MIT](LICENSE).
