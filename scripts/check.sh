#!/usr/bin/env bash
# Local CI: formatting, lints, tests, and release size report.
# Flags: --windows also lints the Windows target (needs x86_64-w64-mingw32-gcc and
# `rustup target add x86_64-pc-windows-gnu`); --size reports the release size.
set -euo pipefail
cd "$(dirname "$0")/.."
windows=false size=false
for arg in "$@"; do
  case "$arg" in
    --windows) windows=true ;;
    --size) size=true ;;
    *) echo "unknown flag: $arg" >&2; exit 2 ;;
  esac
done
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --quiet
cargo clippy -p dman --no-default-features --all-targets -- -D warnings
cargo test -p dman --no-default-features --quiet
if $windows; then
  cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
fi
if $size; then
  CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl -p dman --quiet
  bin=target/x86_64-unknown-linux-musl/release/dman
  printf 'dman release (musl, stripped): %s bytes (%.2f MiB)\n' \
    "$(stat -c %s "$bin")" "$(echo "$(stat -c %s "$bin") / 1048576" | bc -l)"
fi
