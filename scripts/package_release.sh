#!/usr/bin/env bash
# Package a deterministic release bundle for one platform.
#
# Usage: scripts/package_release.sh PLATFORM [TAG] [OUTDIR]
# or:    scripts/package_release.sh VERSION PLATFORM [TAG] [OUTDIR]
#   VERSION  numeric version without leading v (default: contents of VERSION)
#   PLATFORM linux-amd64 or linux-arm64
#   TAG      release tag (default: v$VERSION)
#   OUTDIR   output directory (default: release-assets)
#
# Expects ./scripts/build_ffi.sh to have staged dist/{lib,include,bin}.
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

FILE_VERSION="$(tr -d '[:space:]' < VERSION)"
if [ "${1:-}" = "linux-amd64" ] || [ "${1:-}" = "linux-arm64" ]; then
    VERSION="$FILE_VERSION"
    PLATFORM="$1"
    TAG="${2:-v$VERSION}"
    OUTDIR="${3:-release-assets}"
else
    VERSION="${1:-$FILE_VERSION}"
    PLATFORM="${2:?platform}"
    TAG="${3:-v$VERSION}"
    OUTDIR="${4:-release-assets}"
fi
if [ "$VERSION" != "$FILE_VERSION" ]; then
    echo "package_release.sh: VERSION $VERSION != VERSION file $FILE_VERSION" >&2
    exit 1
fi
case "$PLATFORM" in
    linux-amd64|linux-arm64) ;;
    *) echo "package_release.sh: unsupported platform $PLATFORM" >&2; exit 1 ;;
esac

for f in dist/lib/libzarya_tts.a dist/lib/libzarya_tts.so \
         dist/include/zarya_tts.h dist/bin/zarya-tts; do
    if [ ! -f "$f" ]; then
        echo "package_release.sh: missing $f (run scripts/build_ffi.sh first)" >&2
        exit 1
    fi
done

STAGE="$ROOT/build/release-stage-$PLATFORM"
rm -rf "$STAGE"
mkdir -p "$STAGE/include" "$STAGE/docs" "$STAGE/dicts" "$STAGE/tools" "$STAGE/scripts" "$STAGE/tests/c" "$STAGE/configs"

install -m 0644 dist/lib/libzarya_tts.a "$STAGE/libzarya_tts.a"
install -m 0755 dist/lib/libzarya_tts.so "$STAGE/libzarya_tts.so"
install -m 0644 dist/include/zarya_tts.h "$STAGE/include/zarya_tts.h"
install -m 0755 dist/bin/zarya-tts "$STAGE/zarya-tts"
install -m 0644 README.md CHANGELOG.md LICENSE LICENSE-MIT LICENSE-APACHE "$STAGE/"
install -m 0644 docs/*.md "$STAGE/docs/"
install -m 0644 dicts/*.tsv "$STAGE/dicts/"
install -m 0644 tools/metrics.py "$STAGE/tools/"
install -m 0755 scripts/quality_gate.py "$STAGE/scripts/quality_gate.py"
install -m 0644 tests/c/abi_smoke.c "$STAGE/tests/c/abi_smoke.c"
install -m 0644 configs/example.env "$STAGE/configs/example.env"
printf '%s\n' "$VERSION" > "$STAGE/VERSION"
chmod 0644 "$STAGE/VERSION"

# Normalise timestamps and permissions inside the stage tree.
find "$STAGE" -type d -exec chmod 0755 {} +
find "$STAGE" -type f ! -perm -u+x -exec chmod 0644 {} +
find "$STAGE" -type f -perm -u+x -exec chmod 0755 {} +
find "$STAGE" -exec touch -h -d '@0' {} +

(
    cd "$STAGE"
    find . -type f ! -name SHA256SUMS -printf '%P\n' | LC_ALL=C sort \
        | while IFS= read -r rel; do printf '%s  %s\n' "$(sha256sum "$rel" | cut -d' ' -f1)" "$rel"; done \
        > SHA256SUMS
    chmod 0644 SHA256SUMS
    touch -d '@0' SHA256SUMS
)

mkdir -p "$OUTDIR"
OUTDIR="$(cd "$OUTDIR" && pwd)"
ARCHIVE="zarya-tts-${VERSION}-${PLATFORM}.tar.gz"
(
    cd "$STAGE"
    find . -mindepth 1 -printf '%P\n' | LC_ALL=C sort \
        | tar --format=gnu --no-recursion --mtime='UTC 1970-01-01' \
              --owner=0 --group=0 --numeric-owner -cf - -T - \
        | gzip -n -9 > "$OUTDIR/$ARCHIVE"
)
(
    cd "$OUTDIR"
    sha256sum "$ARCHIVE" > "${ARCHIVE}.sha256"
)

RUSTC_VERSION="$(rustc --version 2>/dev/null || echo unknown)"
python3 - "$OUTDIR" "$ARCHIVE" "$VERSION" "$TAG" "$PLATFORM" "$RUSTC_VERSION" "$STAGE" <<'PY'
import hashlib, json, os, sys
outdir, archive, version, tag, platform, rustc, stage = sys.argv[1:]
files = {}
for root, _dirs, names in os.walk(stage):
    for name in sorted(names):
        if name == "SHA256SUMS" and root == stage:
            continue
        path = os.path.join(root, name)
        rel = os.path.relpath(path, stage)
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        files[rel] = h.hexdigest()
archive_hash = hashlib.sha256(open(os.path.join(outdir, archive), "rb").read()).hexdigest()
manifest = {
    "name": "zarya-tts",
    "version": version,
    "tag": tag,
    "platform": platform,
    "archive": archive,
    "archive_sha256": archive_hash,
    "rustc": rustc,
    "files": dict(sorted(files.items())),
}
path = os.path.join(outdir, f"zarya-tts-{version}-{platform}.manifest.json")
with open(path, "w", encoding="utf-8") as f:
    json.dump(manifest, f, indent=2, sort_keys=True)
    f.write("\n")
PY
chmod +x scripts/*.sh scripts/*.py tools/*.py 2>/dev/null || true
echo "packaged:"
ls -l "$OUTDIR"
