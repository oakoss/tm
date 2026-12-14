#!/usr/bin/env bash
# Install main's tm as the tm work is tracked with (docs/contributing/task-tracking.md).
#
# Only main goes live: a branch that changes the store's format must never write
# the real Workspace. It installs into ~/.local, not ~/.cargo/bin, which mise
# treats as its Rust toolchain's and shims, so every call and hook would start
# mise first.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

refuse() {
  echo "install: $1" >&2
  exit 1
}

[[ "$(git branch --show-current)" == main ]] || refuse "check out main first; only main's tm tracks work"
[[ -z "$(git status --porcelain)" ]] || refuse "the tree has changes; commit or stash them first"
git fetch --quiet origin main || refuse "cannot fetch origin/main to check this is its latest"
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] ||
  refuse "main is not level with origin/main; git pull --ff-only first"

root="$HOME/.local"
cargo install --locked --path crates/tm-cli --root "$root"

hash -r
found=$(command -v tm || true)
case "$found" in
  "$root/bin/tm") ;;
  "") refuse "installed $root/bin/tm, but $root/bin is not on PATH; add it" ;;
  "${CARGO_HOME:-$HOME/.cargo}/bin/tm")
    refuse "installed $root/bin/tm, but PATH finds an older cargo install first; remove it with cargo uninstall tm-cli" ;;
  *) refuse "installed $root/bin/tm, but PATH finds $found first; put $root/bin ahead of it" ;;
esac
"$found" --version
