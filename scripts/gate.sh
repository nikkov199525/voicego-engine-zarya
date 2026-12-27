#!/usr/bin/env bash
# Build, test, format, C ABI smoke and cross-target checks for the Zarya crate.
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTFLAGS="${RUSTFLAGS:--D warnings}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
PACK="${ZARYA_TEST_PACK:-voices/sonya}"

echo "== fmt =="
cargo fmt --check

echo "== clippy =="
# Mirror CI: clippy reports style suggestions without failing the gate.
RUSTFLAGS="" cargo clippy --all-targets --locked

echo "== build release (lib, bins, examples) =="
cargo build --release --locked --lib --bins --examples

echo "== unit/integration tests =="
if [ -f "$PACK/meta.tsv" ]; then
  ZARYA_TEST_PACK="$(cd "$(dirname "$PACK")" && pwd)/$(basename "$PACK")" cargo test --release --locked
else
  echo "note: voice pack not found at $PACK; pack-dependent tests will skip"
  cargo test --release --locked
fi

echo "== CLI preset listing =="
"$TARGET_DIR/release/zarya-tts" --list-presets | grep -qx softlow

if [ -f "$PACK/meta.tsv" ]; then
  echo "== C ABI smoke =="
  cc -O2 -Wall -Wextra -I include tests/c/abi_smoke.c \
    -L "$TARGET_DIR/release" -lzarya_tts \
    -Wl,-rpath,"$(cd "$TARGET_DIR/release" && pwd)" \
    -lm -lpthread -ldl -o "$TARGET_DIR/abi_smoke"
  "$TARGET_DIR/abi_smoke" "$PACK"
fi

echo "== cross-check aarch64/NEON codegen =="
if command -v rustup >/dev/null 2>&1 && rustup target list --installed 2>/dev/null | grep -q aarch64-unknown-linux-gnu; then
  cargo check --release --target aarch64-unknown-linux-gnu --lib --bins
else
  echo "note: aarch64 target not installed; skipping NEON cross-check"
fi

echo "== dynamic dependencies (shared library) =="
ldd "$TARGET_DIR/release/libzarya_tts.so" | sed 's/^/  /'

echo "gate OK"
