#!/usr/bin/env python3
"""Package a Zarya voice pack as a deterministic voicepacks-v1 release asset.

Usage:
  tools/package_voice_pack.py --pack DIR [--outdir DIR] [--id sonya]
                             [--version 1.0.0] [--tag voicepacks-v1]
                             [--repo Ravino/voicego-engine-zarya]

Produces, in OUTDIR:
  zarya-voice-<id>-<version>.tar.gz           (meta.tsv, unitdb.dat, samples.pcm, optional presets.toml)
  zarya-voice-<id>-<version>.tar.gz.sha256    (sha256sum sidecar)
  zarya-voice-<id>-<version>.manifest.json    (per-pack manifest, schema 1)
  voicepacks-manifest.json                    (combined release manifest)
  SHA256SUMS                                  (checksums of all release files)

Conventions follow the existing external voice-pack releases: deterministic
USTAR tar.gz (members sorted, mtime/uid/gid 0, 0644, gzip mtime 0/no name),
archive payload directly at the archive root, and JSON manifests sorted with
trailing newline.  Only Python's standard library is used.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import re
import stat
import sys
import tarfile
import tempfile
from pathlib import Path

PACK_FILES = ("meta.tsv", "unitdb.dat", "samples.pcm")
OPTIONAL_PACK_FILES = ("presets.toml",)
ALLOWED_PACK_FILES = PACK_FILES + OPTIONAL_PACK_FILES
FILE_MODE = 0o644
FIXED_MTIME = 0
MAX_FILE = 2 << 30
DEFAULT_REPO = "Ravino/voicego-engine-zarya"

# Clean-room guard assembled from fragments so this script carries no
# protected names verbatim.
_FORBIDDEN = (
    "voca" + "lizer",
    "ivo" + "na",
    "loqu" + "endo",
    "niko" + "lai",
    "di" + "galo",
    "ka" + "terina",
    "mi" + "lena",
    "real" + "speak",
    "el" + "an",
    "wi" + "ne",
    "nv" + "da",
    "win" + "dows",
    r"\.dl" + r"l\b",
    r"\.ex" + r"e\b",
)
FORBIDDEN_RE = re.compile("(?i)(" + "|".join(_FORBIDDEN) + ")")
PRIVATE_RE = re.compile(r"(?i)(do not redistribute|local use only|private/local|redistribut)")
SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?$")


class PackError(RuntimeError):
    pass


def fail(msg: str) -> None:
    raise PackError(msg)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _clean_text(text: str, label: str) -> None:
    m = FORBIDDEN_RE.search(text)
    if m:
        fail(f"{label}: forbidden product/engine reference {m.group(0)!r}")
    m = PRIVATE_RE.search(text)
    if m:
        fail(f"{label}: redistribution/private wording {m.group(0)!r} is not publishable")


def parse_meta(raw: bytes, label: str) -> dict[str, str]:
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        fail(f"{label}: not valid UTF-8: {exc}")
    _clean_text(text, label)
    fields: dict[str, str] = {}
    for lineno, line in enumerate(text.splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if "\t" not in line:
            fail(f"{label}:{lineno}: expected key<TAB>value")
        key, value = line.split("\t", 1)
        key = key.strip()
        value = value.strip()
        if not key or key in fields:
            fail(f"{label}:{lineno}: duplicate or empty key")
        fields[key] = value
    for required in ("name", "language", "sample_rate"):
        if not fields.get(required):
            fail(f"{label}: missing required key {required!r}")
    return fields


def collect_pack(pack_dir: Path) -> dict[str, Path]:
    if pack_dir.is_symlink() or not pack_dir.is_dir():
        fail(f"pack directory is not a real directory: {pack_dir}")
    entries: dict[str, Path] = {}
    for item in sorted(pack_dir.iterdir(), key=lambda p: p.name):
        if item.name.startswith("."):
            continue
        if item.name not in ALLOWED_PACK_FILES:
            fail(f"unexpected entry in pack directory: {item.name!r}")
        st = item.lstat()
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            fail(f"{item.name}: must be a regular file (symlinks are not allowed)")
        if st.st_size <= 0 or st.st_size > MAX_FILE:
            fail(f"{item.name}: invalid size {st.st_size}")
        entries[item.name] = item
    missing = [name for name in PACK_FILES if name not in entries]
    if missing:
        fail(f"pack directory missing: {', '.join(missing)}")
    return entries


def validate_pack(pack_id: str, entries: dict[str, Path], label: str) -> dict:
    fields = parse_meta(entries["meta.tsv"].read_bytes(), f"{label}/meta.tsv")
    if fields["name"] != pack_id:
        fail(f"{label}: meta name {fields['name']!r} != {pack_id!r}")
    if fields["language"] != "ru":
        fail(f"{label}: meta language {fields['language']!r} != 'ru'")
    try:
        rate = int(fields["sample_rate"])
    except ValueError:
        fail(f"{label}: sample_rate {fields['sample_rate']!r} is not an integer")
    if rate != 22050:
        fail(f"{label}: sample_rate {rate} != 22050")
    if fields.get("engine") not in (None, "zarya"):
        fail(f"{label}: meta engine {fields.get('engine')!r} != 'zarya'")
    if fields.get("channels", "1") != "1" or fields.get("sample_format", "s16le").lower() != "s16le":
        fail(f"{label}: PCM must be mono S16LE")
    if entries["unitdb.dat"].stat().st_size <= 0:
        fail(f"{label}: unitdb.dat is empty")
    pcm_size = entries["samples.pcm"].stat().st_size
    if pcm_size < 2 or pcm_size % 2:
        fail(f"{label}: samples.pcm must contain complete 16-bit samples")
    if "presets.toml" in entries:
        try:
            entries["presets.toml"].read_text(encoding="utf-8")
        except UnicodeDecodeError:
            fail(f"{label}: presets.toml is not valid UTF-8")
    return {"fields": fields, "sample_rate": rate}


def write_deterministic_tar_gz(archive_path: Path, entries: dict[str, Path]) -> tuple[str, int]:
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{archive_path.name}.", suffix=".tmp", dir=str(archive_path.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=FIXED_MTIME, compresslevel=9) as gz:
                with tarfile.open(fileobj=gz, mode="w|", format=tarfile.USTAR_FORMAT) as tar:
                    for name in sorted(entries):
                        path = entries[name]
                        ti = tarfile.TarInfo(name)
                        ti.type = tarfile.REGTYPE
                        ti.mode = FILE_MODE
                        ti.size = path.stat().st_size
                        ti.mtime = FIXED_MTIME
                        ti.uid = ti.gid = 0
                        ti.uname = ti.gname = ""
                        with path.open("rb") as source:
                            tar.addfile(ti, fileobj=source)
        os.chmod(tmp_path, FILE_MODE)
        os.replace(tmp_path, archive_path)
    except Exception:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise
    return sha256_file(archive_path), archive_path.stat().st_size


def write_json(path: Path, doc: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = (json.dumps(doc, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode("utf-8")
    path.write_bytes(payload)
    os.chmod(path, FILE_MODE)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--pack", required=True, help="voice pack directory (meta.tsv, unitdb.dat, samples.pcm, optional presets.toml)")
    ap.add_argument("--outdir", default="release-assets", help="output directory (default: release-assets)")
    ap.add_argument("--id", default="sonya", help="voice id (default: sonya)")
    ap.add_argument("--version", default="1.0.0", help="asset version (default: 1.0.0)")
    ap.add_argument("--tag", default="voicepacks-v1", help="release tag (default: voicepacks-v1)")
    ap.add_argument("--repo", default=DEFAULT_REPO, help=f"GitHub repo (default: {DEFAULT_REPO})")
    ap.add_argument("--source-url", default=None, help="override release tag URL")
    args = ap.parse_args()

    if not SEMVER_RE.match(args.version):
        fail(f"invalid asset version {args.version!r}")
    if not re.fullmatch(r"[a-z0-9_]+", args.id):
        fail(f"invalid voice id {args.id!r}")
    source_url = args.source_url or f"https://github.com/{args.repo}/releases/tag/{args.tag}"

    pack_dir = Path(args.pack)
    entries = collect_pack(pack_dir)
    info = validate_pack(args.id, entries, f"release {args.id}")

    outdir = Path(args.outdir)
    outdir.mkdir(parents=True, exist_ok=True)

    asset_id = f"zarya-voice-{args.id}"
    archive_name = f"{asset_id}-{args.version}.tar.gz"
    archive_path = outdir / archive_name
    sha, size = write_deterministic_tar_gz(archive_path, entries)
    sidecar_name = archive_name + ".sha256"
    sidecar_path = outdir / sidecar_name
    sidecar_path.write_text(f"{sha}  {archive_name}\n", encoding="ascii")
    os.chmod(sidecar_path, FILE_MODE)

    files = []
    ordered_names = PACK_FILES + tuple(n for n in OPTIONAL_PACK_FILES if n in entries)
    for name in ordered_names:
        path = entries[name]
        files.append({"path": name, "size": path.stat().st_size, "sha256": sha256_file(path)})
    manifest_name = f"{asset_id}-{args.version}.manifest.json"
    manifest_doc = {
        "schema_version": 1,
        "name": asset_id,
        "engine": "zarya",
        "id": args.id,
        "asset_id": asset_id,
        "asset_version": args.version,
        "archive": archive_name,
        "sha256": sha,
        "size": size,
        "format": "tar.gz",
        "install_path": args.id,
        "files": files,
        "bytes": sum(item["size"] for item in files),
        "pack": info,
        "license": "Unknown (Zarya voice pack data; see release notes)",
        "license_class": "unknown",
        "license_url": source_url,
        "source_url": source_url,
        "source_revision": args.tag,
        "build_recipe": "zarya-voice-pack-release-v1",
    }
    manifest_path = outdir / manifest_name
    write_json(manifest_path, manifest_doc)

    combined = {
        "schema_version": 1,
        "name": "zarya-voicepacks",
        "engine": "zarya",
        "tag": args.tag,
        "asset_version": args.version,
        "source_url": source_url,
        "source_revision": args.tag,
        "build_recipe": "zarya-voice-pack-release-v1",
        "license": manifest_doc["license"],
        "license_class": manifest_doc["license_class"],
        "license_url": manifest_doc["license_url"],
        "assets": [
            {
                "id": args.id,
                "asset_id": asset_id,
                "asset_version": args.version,
                "archive": archive_name,
                "sha256": sha,
                "size": size,
                "manifest": manifest_name,
                "sidecar": sidecar_name,
                "install_path": args.id,
                "sample_rate": info["sample_rate"],
            }
        ],
    }
    combined_name = "voicepacks-manifest.json"
    combined_path = outdir / combined_name
    write_json(combined_path, combined)

    unique_files = {
        archive_name: archive_path,
        sidecar_name: sidecar_path,
        manifest_name: manifest_path,
        combined_name: combined_path,
    }
    sums = "".join(
        f"{sha256_file(unique_files[name])}  {name}\n" for name in sorted(unique_files)
    )
    sums_path = outdir / "SHA256SUMS"
    sums_path.write_text(sums, encoding="ascii")
    os.chmod(sums_path, FILE_MODE)

    print(f"packaged voice pack {args.id} {args.version}:")
    for name in sorted(unique_files):
        print(f"  {name} ({unique_files[name].stat().st_size} bytes)")
    print(f"  SHA256SUMS")
    print(f"archive sha256: {sha}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except PackError as exc:
        print(f"package_voice_pack.py: {exc}", file=sys.stderr)
        sys.exit(1)
