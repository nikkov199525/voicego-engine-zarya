#!/usr/bin/env bash
# Compile and run the small C consumer against the staged staticlib + header.
# Requires dist/lib/libzarya_tts.a and dist/include/zarya_tts.h
# (run scripts/build_ffi.sh first).
#
# Usage: scripts/ffi_c_test.sh [pack_dir]
# Defaults: ZARYA_TEST_PACK, then voices/sonya.
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CC="${CC:-cc}"
if ! command -v "$CC" >/dev/null 2>&1; then
    echo "ffi_c_test.sh: C compiler $CC not found; SKIP" >&2
    exit 0
fi
if [ ! -f dist/lib/libzarya_tts.a ] || [ ! -f dist/include/zarya_tts.h ]; then
    echo "ffi_c_test.sh: dist/lib/libzarya_tts.a or dist/include/zarya_tts.h missing; run scripts/build_ffi.sh" >&2
    exit 1
fi

PACK_DIR="${1:-${ZARYA_TEST_PACK:-voices/sonya}}"
if [ ! -f "$PACK_DIR/meta.tsv" ]; then
    echo "ffi_c_test.sh: voice pack $PACK_DIR/meta.tsv not present; SKIP" >&2
    exit 0
fi

mkdir -p build
"$CC" -O2 -Wall -Wextra -I dist/include tests/c/abi_smoke.c \
    dist/lib/libzarya_tts.a -lpthread -ldl -lm -o build/abi_smoke
./build/abi_smoke "$PACK_DIR"
