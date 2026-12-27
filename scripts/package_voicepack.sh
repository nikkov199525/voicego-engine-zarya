#!/usr/bin/env bash
# Package a clean Zarya voice pack for the voicepacks-v1 release.
#
# Usage: scripts/package_voicepack.sh PACK_DIR [OUTDIR]
# Defaults: OUTDIR=release-assets, voice id sonya, asset version 1.0.0,
# tag voicepacks-v1.  Produces zarya-voice-sonya-1.0.0.tar.gz, .sha256,
# .manifest.json, voicepacks-manifest.json and SHA256SUMS.
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
PACK_DIR="${1:?usage: scripts/package_voicepack.sh PACK_DIR [OUTDIR]}"
OUTDIR="${2:-release-assets}"
exec python3 tools/package_voice_pack.py --pack "$PACK_DIR" --outdir "$OUTDIR" \
    --id sonya --version 1.0.0 --tag voicepacks-v1
