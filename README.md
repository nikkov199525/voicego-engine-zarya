# Zarya TTS engine (`zarya-tts`, voice `sonya`)

**zarya** is an independent, dependency-free, clean-room Russian text-to-speech
engine written in Rust: a streaming unit-selection synthesizer with
pitch-synchronous concatenation (TD-PSOLA), a built-in Russian G2P/lexicon
frontend, runtime SIMD dispatch, optional sentence-parallel synthesis and a
stable C ABI v1 (`zarya_tts_*`). The default voice is **`sonya`** (Russian,
22,050 Hz mono S16LE).

The crate ships **no voice data**: audio samples, the unit database and
metadata live in an external voice pack directory (see
[docs/VOICE_PACK.md](docs/VOICE_PACK.md)). The default build is self-contained
Rust with no third-party crates or C libraries.

## Build

Use any Rust 1.80+ toolchain (there are no dependencies):

```sh
cargo build --release --locked
```

Artifacts (under `target/release/` unless `CARGO_TARGET_DIR` is set):

- `zarya-tts` — command-line synthesizer;
- `libzarya_tts.so` / `libzarya_tts.a` — shared/static C ABI library;
- header: `include/zarya_tts.h`.

Voice pack discovery order: `ZARYA_VOICE_DIR`, then
`$VOICEGO_VOICES_DIR/zarya` and `$VOICEGO_VOICES_DIR/sonya`, then
`$XDG_DATA_HOME/voicego/voices/zarya`, then `voices/sonya` or `sonya_pack`.
An explicit pack directory always wins with `--pack`.

## Voice packs

A pack is a directory with three files (external data, never committed):

```text
sonya/
  meta.tsv      # key<TAB>value metadata: name, language, sample_rate, version
  unitdb.dat    # binary unit database (format in docs/VOICE_PACK.md)
  samples.pcm   # raw mono S16LE PCM corpus at the pack sample rate
```

See [docs/VOICE_PACK.md](docs/VOICE_PACK.md) for the full layout, unit
database table offsets, raw phone alphabet and half-pairing rules. The
`scripts/package_voicepack.sh` tool (backed by
`tools/package_voice_pack.py`) packages a clean `sonya` pack as a
deterministic `zarya-voice-sonya-1.0.0.tar.gz` archive with `.sha256` and
`.manifest.json` sidecars for the `voicepacks-v1` release; see
[docs/PACKAGING.md](docs/PACKAGING.md).

## CLI

```sh
zarya-tts --pack /path/to/sonya --text "Привет, как дела?" --out hello.wav
zarya-tts --pack /path/to/sonya --text-file input.txt --out long.wav --jobs 4
zarya-tts --pack /path/to/sonya --text "Привет" --out hello.wav --stream --chunk 256
zarya-tts --pack /path/to/sonya --text "Привет" --out hello.wav --rate 1.2 --pitch 1.1 --tone 0.2 --volume 1.0
zarya-tts --pack /path/to/sonya --text "необычноеслово" --print-phones
zarya-tts --pack /path/to/sonya --text "Привет" --dict custom_dict.tsv --out hello.wav
```

Options: `--pack DIR`, `--voice NAME`, `--text TEXT`, `--text-file FILE`,
`--out WAV`, `--dict PATH`, `--rate R`, `--pitch P`, `--tone T`, `--volume V`,
`--chunk N`, `--jobs N`, `--stream`, `--cancel-chunks N`, `--print-phones`,
`--dump-plan`, `--simd`, `--version`, `--help`.

Controls are clamped to safe ranges: rate 0.4–4.0, pitch 0.5–2.0, tone
-1.0–1.0, volume 0.0–4.0. `--cancel-chunks N` cancels after N callbacks and
exits with status 3; `--stream` reports init time, total synthesis time,
callback count and first-callback latency. `--print-phones` shows raw phones
from the frontend, `--dump-plan` prints the phrase plan, `--simd` reports the
selected overlap-add backend, and `--dict PATH` overlays a custom dictionary
file or directory.

## Dictionaries

Built-in Russian dictionaries live in `dicts/*.tsv` and are overlaid by
`ZARYA_DICT_DIR`, then per-call `--dict PATH` /
`SynthParams::dict_path` / `zarya_tts_params.dict_path`:

| File | Purpose |
|---|---|
| `ru_stress.tsv` | word stress lexicon |
| `ru_stress_overlay.tsv` | common stress additions/fixes |
| `ru_homographs.tsv` | context-sensitive stress rules |
| `ru_abbreviations.tsv` | abbreviation expansions |
| `ru_numbers.tsv` | Russian number forms |
| `ru_pronunciation.tsv` | whole-word raw-phone exceptions |

See [docs/DICTIONARIES.md](docs/DICTIONARIES.md) for formats, section
headers, loading order and error handling.

## C ABI v1

`include/zarya_tts.h` exposes opaque engine and stream handles, parameter
initialization helpers, streaming PCM callbacks, thread-safe stream
cancellation, JSON voice listing and error strings:

```c
zarya_tts_engine *eng = NULL;
zarya_tts_params p;
zarya_tts_params_init_low_latency(&p);
zarya_tts_engine_new("/path/to/sonya", &eng);
zarya_tts_stream *st = NULL;
zarya_tts_stream_new(eng, &p, &st);
zarya_tts_stream_synthesize(st, "Привет", on_pcm, userdata);
zarya_tts_stream_free(st);
zarya_tts_engine_free(eng);
```

Callbacks receive mono signed 16-bit PCM at the pack sample rate (22,050 Hz);
returning zero cancels synthesis. All functions are panic-safe and return
negative `ZARYA_TTS_ERR_*` codes with a thread-local message from
`zarya_tts_last_error()`. See [docs/ABI.md](docs/ABI.md).

## Architecture

| Module | Role |
|---|---|
| `src/g2p.rs` | Russian normalization, numbers/abbreviations, stress/homograph/pronunciation dictionaries, G2P to the 57-symbol raw phone alphabet, voicing assimilation |
| `src/selector.rs` | unit candidate lookup scoring: fitted context duration target + candidate rank + splice/paired-half cost |
| `src/psola.rs` | phase-aligned COLA unit joins and TD-PSOLA target-F0 shaping around the voice base F0 |
| `src/simd.rs` | runtime CPU dispatch for overlap-add (`AVX2`/`SSE2`/`NEON`/scalar) |
| `src/synth.rs` | pack loader, phrase planning, streaming sink, parallel sentence synthesis |
| `src/unitdb.rs` | binary unit database loader/lookup with bounds-checked records and allocation-free lookup |
| `src/ffi.rs` | stable `zarya_tts_*` C ABI v1 |

Synthesis pipeline: normalize/G2P -> per-phrase raw phones -> per-phone left/right
half selection from the unit database -> corpus slices joined with period-aligned
Hann/COLA crossfades or sample-exact paired halves -> phrase-level TD-PSOLA F0
contour, tone and gain -> chunked PCM callback. Long texts split at sentence
boundaries for `--jobs > 1` produce sample-identical output to sequential mode.

## Tests, benchmarks and gates

```sh
cargo test --release --locked
ZARYA_TEST_PACK=/path/to/sonya cargo test --release --locked
ZARYA_TEST_PACK=/path/to/sonya cargo run --release --example bench
scripts/gate.sh                # fmt, build, tests, C ABI smoke, cross-check
ZARYA_TEST_PACK=/path/to/sonya scripts/demo.sh out/
scripts/quality_gate.py --pair own.wav:ref.wav ...
```

Tests cover G2P raw phones and reductions, dictionary overlays and error paths,
unit database bounds/truncation, SIMD scalar equivalence, PSOLA pitch/duration,
streaming chunking, callback/concurrent cancellation, parallel/sequential
equivalence, controls and C ABI lifecycle. Objective quality metrics (duration,
log-band correlation, DTW, envelope, F0, clicks/shimmer) live in
`tools/metrics.py` and `scripts/quality_gate.py`. Pack-dependent tests skip
with a clear note when no pack is available.

## Release and CI

`.github/workflows/ci.yml` runs formatting, clippy, tests, C ABI build and
synthetic-pack smoke, shared-library dependency/symbol checks and a
deterministic bundle dry run. `.github/workflows/release.yml` triggers on
`v*` tags and publishes `zarya-tts-<version>-linux-{amd64,arm64}.tar.gz` with
`.sha256` and `.manifest.json` sidecars built by
`scripts/build_ffi.sh` + `scripts/package_release.sh`; the version is read from
`VERSION`. Voice packs are published separately on the `voicepacks-v1` release.
See [docs/PACKAGING.md](docs/PACKAGING.md).

## Documentation

- `docs/VOICE_PACK.md` — external voice pack layout, unit database format,
  raw phone alphabet and metadata.
- `docs/DICTIONARIES.md` — stress, pronunciation, homograph, abbreviation and
  number dictionaries, overlays and loading order.
- `docs/ABI.md` — C ABI v1 reference and thread/memory rules.
- `docs/PROVENANCE.md` — clean-room provenance, data boundary and licence.
- `docs/PACKAGING.md` — release bundles, voice pack archive and verification.

## License

Dual-licensed under MIT OR Apache-2.0; see `LICENSE`, `LICENSE-MIT` and
`LICENSE-APACHE`.
