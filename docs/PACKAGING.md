# Packaging and release notes

This repository publishes two kinds of assets:

1. engine release bundles on tags `v<version>` (from the `VERSION` file):
   `zarya-tts-<version>-linux-{amd64,arm64}.tar.gz`;
2. voice pack data archives on the `voicepacks-v1` release:
   `zarya-voice-sonya-1.0.0.tar.gz`.

Nothing in this document is pushed automatically. Release publication is a
manual, reviewed action by the maintainer.

## Engine release bundles

Prerequisites: Rust toolchain (or set `ZARYA_RUST_TOOLCHAIN` to a rustup root
containing `cargo/` and `rustup/`), `cc`, `python3`, `tar`, `gzip`, `sha256sum`.

```sh
cargo build --release --locked
./scripts/build_ffi.sh --locked          # stages dist/{lib,include,bin}
VERSION="$(tr -d '[:space:]' < VERSION)"
./scripts/package_release.sh "$VERSION" linux-amd64 "v$VERSION" release-assets
```

`package_release.sh` accepts either the original positional form
`VERSION PLATFORM TAG [OUTDIR]` or `PLATFORM [TAG] [OUTDIR]` (with the version
read from `VERSION`). It refuses a `VERSION` argument that differs from the
`VERSION` file.

Archive layout (directly at the archive root, deterministic USTAR tar.gz with
sorted members, mtime 0, owner 0 and `gzip -n -9`):

```text
libzarya_tts.a
libzarya_tts.so
zarya-tts
include/zarya_tts.h
README.md
CHANGELOG.md
LICENSE
LICENSE-MIT
LICENSE-APACHE
VERSION
SHA256SUMS
docs/*.md
dicts/*.tsv
tools/metrics.py
scripts/quality_gate.py
tests/c/abi_smoke.c
configs/example.env
```

Sidecars written next to the archive:

- `zarya-tts-<version>-<platform>.tar.gz.sha256` — `sha256sum` sidecar;
- `zarya-tts-<version>-<platform>.manifest.json` — schema 1 JSON with
  `name:"zarya-tts"`, `version`, `tag`, `platform`, `archive`,
  `archive_sha256`, `rustc` and the sorted `files` map of member paths to
  SHA-256 digests.

`package_release.sh` is deterministic: building twice from the same staged
files produces byte-identical archives. The CI workflow checks this and also
verifies that `libzarya_tts.so` has only libc/libm/libgcc runtime dependencies
and exports only `zarya_tts_*` symbols.

The release workflow (`.github/workflows/release.yml`) triggers on
`v[0-9]*` tags, checks that the tag equals `v$(cat VERSION)`, builds amd64 on
`ubuntu-24.04` and arm64 on `ubuntu-24.04-arm`, and uploads both archives with
their `.sha256`/`.manifest.json` sidecars to the GitHub Release. Tag patterns
starting with `v` but not a digit (for example `voicepacks-v1`) do not trigger
the engine workflow.

## Voice pack archive (`voicepacks-v1`)

A voice pack is external data and is never committed to git. Package a clean
directory containing exactly `meta.tsv`, `unitdb.dat` and `samples.pcm`
(plus optional `presets.toml` for pack-defined personas; see `VOICE_PACK.md`)
(regular files, no symlinks):

```sh
./scripts/package_voicepack.sh /path/to/sonya release-assets
# equivalent to:
# python3 tools/package_voice_pack.py --pack /path/to/sonya \
#     --outdir release-assets --id sonya --version 1.0.0 --tag voicepacks-v1
```

Outputs:

- `zarya-voice-sonya-1.0.0.tar.gz` — deterministic USTAR tar.gz whose root
  members are exactly `meta.tsv`, `unitdb.dat` and `samples.pcm` (no wrapper
  directory);
- `zarya-voice-sonya-1.0.0.tar.gz.sha256` — `sha256sum` sidecar;
- `zarya-voice-sonya-1.0.0.manifest.json` — schema 1 per-pack manifest with
  `name`/`asset_id` `zarya-voice-sonya`, `engine: "zarya"`, `id: "sonya"`,
  `asset_version`, `archive`, `sha256`, `size`, `format: "tar.gz"`,
  `install_path: "sonya"`, `files` (`meta.tsv`, `unitdb.dat`, `samples.pcm`
  with size and SHA-256), `bytes`, `pack` (parsed `meta.tsv` fields and
  numeric `sample_rate`), licence fields, `source_url`, `source_revision` and
  `build_recipe: "zarya-voice-pack-release-v1"`;
- `voicepacks-manifest.json` — combined release manifest (`schema_version: 1`,
  `name: "zarya-voicepacks"`, engine/tag/version/licence metadata and an
  `assets` array with one entry for `sonya`), matching the shape consumed by
  the voicego voice-pack pinning tooling;
- `SHA256SUMS` — checksums of the archive, sidecar and both manifests.

The tool validates pack metadata (`name` matches the voice id, `language` is
`ru`, `sample_rate` is `22050`, `engine` if present is `zarya`), rejects
symlinks/unexpected files, and scans `meta.tsv` for product/engine names and
redistribution restrictions. To publish, upload all five files to the
`voicepacks-v1` release of `Ravino/voicego-engine-zarya` only after confirming
redistribution rights for the voice data; the archive is data-only and
contains no native code.

The synthetic pack from `scripts/make_synthetic_pack.py` uses the same layout
with a single generated sine unit and lets CI exercise the C ABI and the
voice-pack packaging dry run without private data.

## Local verification checklist

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked
cargo test --release --locked
ZARYA_TEST_PACK=/path/to/sonya cargo test --release --locked
./scripts/gate.sh
./scripts/build_ffi.sh --locked
./scripts/package_release.sh "$(cat VERSION)" linux-amd64 "v$(cat VERSION)" release-assets
tar -tzf release-assets/zarya-tts-$(cat VERSION)-linux-amd64.tar.gz
```

All temporary files and build outputs stay under the repository (`target/`,
`build/`, `dist/`, `out/`, `release-assets/`, `voices/`), which are ignored by
git. Do not build the arm64 bundle locally; the release workflow matrix
handles it.

## Local verification record — 0.1.0 (2026-12-27)

- Toolchain: project-local rustc/cargo 1.101.0 (`stable-x86_64-unknown-linux-gnu`).
- `cargo fmt --all -- --check` and `cargo clippy --all-targets --locked`: clean
  (clippy style warnings only, exit 0).
- `cargo build --release --locked`: ok.
- `ZARYA_TEST_PACK=<real sonya pack> cargo test --release --locked`: 27 passed,
  0 failed (4 + 5 + 5 + 4 + 6 + 3 across unit/integration targets).
- `scripts/gate.sh` with the real pack: gate OK; C ABI smoke ok
  (`stream chunks=116 samples=29556`).
- Synthetic pack C ABI smoke (`scripts/make_synthetic_pack.py` +
  `scripts/ffi_c_test.sh`): `stream chunks=297 samples=75927`, `abi_smoke ok`.
- `scripts/package_release.sh`: deterministic (two runs byte-identical),
  `zarya-tts-0.1.0-linux-amd64.tar.gz` = 8,138,426 bytes,
  archive SHA-256 `9042688c936c695b9d448fd9ed01bf419195393e38d7479702693753b4315597`.
- Packaged CLI smoke (`zarya-tts --pack <sonya> --text "Привет, это голос Соня."`):
  WAV 37,908 frames at 22,050 Hz mono S16LE (1.719 s), rms 3876.8,
  peak 23102, SIMD backend `avx2`.
- `scripts/package_voicepack.sh`: `zarya-voice-sonya-1.0.0.tar.gz` =
  429,117,153 bytes, archive SHA-256
  `3a9bb3ac757e11a91f5be0f481433f19fe9f7267deed4398ffbc4096a47e976f`;
  archive contains exactly `meta.tsv`, `unitdb.dat`, `samples.pcm`; sidecar,
  `SHA256SUMS` and manifest hashes verified.
- arm64 was not built locally; the release workflow matrix handles it.

## Local verification record — 0.2.0 (2026-12-27)

- Toolchain: project-local rustc/cargo 1.101.0 (`stable-x86_64-unknown-linux-gnu`).
- `cargo fmt --all -- --check`: clean. `cargo clippy --all-targets --locked`:
  exit 0 (pre-existing style warnings only). `cargo build --release --locked`: ok.
- `ZARYA_TEST_PACK=<real sonya pack> cargo test --release --locked`: 44 passed,
  0 failed (15 + 5 + 5 + 5 + 6 + 5 + 3 across unit/integration targets,
  including preset parsing/DSP/objective and FFI/preset tests).
- `scripts/gate.sh` with the real pack: gate OK; C ABI smoke ok with presets
  (`preset warm samples=29803 peak=30716`, `bright samples=29535 peak=31043`,
  `whisper samples=29803 peak=31043`, deterministic hashes, aliases/persona,
  invalid-preset error listing, legacy 0.1 `struct_size` accepted).
- Synthetic pack C ABI smoke (`scripts/make_synthetic_pack.py` +
  `scripts/ffi_c_test.sh`): `abi_smoke ok` with preset hashes differing from
  neutral and peaks < 32767.
- Bench (real pack, `examples/bench`): neutral stream first callback median
  3.46 ms (RTF 0.002); preset warm/whisper/softlow first callback median
  7.56 ms (RTF 0.004); parallel jobs=4 speedup 3.38x with sample-identical
  output; SIMD overlap-add 7132.8 Msample-add/s (AVX2).
- Real-pack listening renders under `/www/voicego/tmp/zarya-persona/out/`
  (neutral, warm, bright, whisper, softlow) and objective analysis:
  F0 -0.62 st (deep) vs +0.18 st (young); formant scale 1.08/0.92 shifts
  spectral centroid 462/356 Hz vs neutral 411 Hz; high shelf +3 dB raises
  5-8 kHz band ~+2.5 dB; breath -14 dB adds ~+8 dB in 5-8 kHz at -12 dB
  residual; all preset peaks <= 32440 (no hard clips).
- `scripts/package_release.sh linux-amd64 v0.2.0`: deterministic (two builds
  byte-identical); bundle includes `CHANGELOG.md` and updated header/docs.
  Release archive checksums are published in the GitHub release sidecars and
  `SHA256SUMS` (the local dry-run checksum is not embedded here because this
  file is itself part of the archive).
- Voice pack data (`voicepacks-v1` asset) was not modified or repackaged;
  optional `presets.toml` is backward compatible and existing three-file packs
  package identically.
- arm64 was not built locally; the release workflow matrix handles it.
