#!/usr/bin/env bash
# Build the zarya-tts Rust crate and stage the C ABI artifacts:
#   target/release/libzarya_tts.{a,so,rlib} -> dist/lib/
#   include/zarya_tts.h                     -> dist/include/
#   target/release/zarya-tts                -> dist/bin/
# Extra arguments are forwarded to `cargo build --release`.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v cargo >/dev/null 2>&1; then
    TOOLCHAIN_ROOT="${ZARYA_RUST_TOOLCHAIN:-}"
    if [ -n "$TOOLCHAIN_ROOT" ] && [ -d "$TOOLCHAIN_ROOT" ]; then
        export CARGO_HOME="${CARGO_HOME:-$TOOLCHAIN_ROOT/cargo}"
        export RUSTUP_HOME="${RUSTUP_HOME:-$TOOLCHAIN_ROOT/rustup}"
        tc="$(find "$TOOLCHAIN_ROOT/rustup/toolchains" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort | head -n 1)"
        if [ -n "$tc" ]; then
            export PATH="$tc/bin:$TOOLCHAIN_ROOT/cargo/bin:$PATH"
        fi
    fi
fi
if ! command -v cargo >/dev/null 2>&1; then
    echo "build_ffi.sh: cargo not found on PATH (set ZARYA_RUST_TOOLCHAIN to a rustup root)" >&2
    exit 1
fi

cargo build --release "$@"

TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
TARGET="${CARGO_BUILD_TARGET:-}"
previous=""
for arg in "$@"; do
    case "$arg" in
        --target=*) TARGET="${arg#--target=}" ;;
        *) if [ "$previous" = --target ]; then TARGET="$arg"; fi ;;
    esac
    previous="$arg"
done
if [ -n "$TARGET" ]; then
    TARGET_DIR="$TARGET_DIR/$TARGET"
fi
ARTIFACTS="$TARGET_DIR/release"

install -d dist/lib dist/include dist/bin
install -m 0644 "$ARTIFACTS/libzarya_tts.a"    dist/lib/libzarya_tts.a
install -m 0755 "$ARTIFACTS/libzarya_tts.so"   dist/lib/libzarya_tts.so
install -m 0644 "$ARTIFACTS/libzarya_tts.rlib" dist/lib/libzarya_tts.rlib
install -m 0755 "$ARTIFACTS/zarya-tts"         dist/bin/zarya-tts
install -m 0644 include/zarya_tts.h              dist/include/zarya_tts.h

echo "staged C ABI artifacts:"
ls -l dist/lib/libzarya_tts.a dist/lib/libzarya_tts.so dist/include/zarya_tts.h
