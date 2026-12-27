#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [ -z "${ZARYA_TEST_PACK:-}" ] && [ -f voices/sonya/meta.tsv ]; then
  export ZARYA_TEST_PACK="$(cd voices/sonya && pwd)"
fi
cargo run --release --example bench "$@"
