#!/usr/bin/env bash
# Builds the replay against one checkout's prebell-core and runs it over the
# saved exhibits.
#
#   tools/earnings-replay/replay.sh CHECKOUT NAME [WORK]
#
# CHECKOUT is a checkout or worktree of this repository; NAME labels the side
# ("main", "branch"). The build is WORK/side-NAME, a crate of its own with its
# own target directory: two sides must never share one (a shared target
# directory gave a stale binary once). Writes WORK/out-NAME.txt, sorted.
# Compare two sides with:
#
#   comm -3 WORK/out-main.txt WORK/out-branch.txt
#
# (lines only on main start at the margin, lines only on the branch are
# indented).
set -euo pipefail

usage="usage: replay.sh CHECKOUT NAME [WORK]"
checkout="$(cd "${1:?$usage}" && pwd)"
name="${2:?$usage}"
tool="$(cd "$(dirname "$0")" && pwd)"
work="${3:-$tool/work}"
mkdir -p "$work"
work="$(cd "$work" && pwd)"
side="$work/side-$name"

mkdir -p "$side/src/bin" "$side/.cargo"
cp "$tool/src/main.rs" "$side/src/main.rs"
cp "$tool/src/bin/probe.rs" "$side/src/bin/probe.rs"
cat > "$side/Cargo.toml" <<TOML
[package]
name = "earnings-replay"
version = "0.1.0"
edition = "2021"

[dependencies]
prebell-core = { path = "$checkout/crates/core" }
regex = "1"
serde_json = "1"

[workspace]
TOML
printf '[build]\ntarget-dir = "target"\n' > "$side/.cargo/config.toml"

cd "$side"
env -u CARGO_TARGET_DIR cargo build --release --quiet
./target/release/earnings-replay "$work/exhibits" "$work/facts" | LC_ALL=C sort > "$work/out-$name.txt"
echo "$(grep -vc '^STORED' "$work/out-$name.txt") acceptances, $(grep -c '^STORED' "$work/out-$name.txt") stored figures ($(grep -c '^STORED.*	same$' "$work/out-$name.txt") same) in $work/out-$name.txt"
