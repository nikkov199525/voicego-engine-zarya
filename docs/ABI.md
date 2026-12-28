# C ABI v1 (`zarya_tts_*`)

Header: `include/zarya_tts.h`. Link against `libzarya_tts.so` or
`libzarya_tts.a` produced by `cargo build --release`.

## Versioning and errors

- `zarya_tts_abi_version()` returns `1`; `ZARYA_TTS_ABI_VERSION` in the header
  must match when compiled against this library. The `zarya_tts_params` struct
  was extended backward-compatibly in 0.2.0 (new trailing fields); the ABI
  version remains `1` because the 0.1.0 struct layout is still accepted (see
  below).
- Return codes: `ZARYA_TTS_OK` (0), `ZARYA_TTS_ERR_INVALID` (-1),
  `ZARYA_TTS_ERR_IO` (-2), `ZARYA_TTS_ERR_SYNTH` (-3),
  `ZARYA_TTS_ERR_CANCELLED` (-4), `ZARYA_TTS_ERR_BUSY` (-5),
  `ZARYA_TTS_ERR_PANIC` (-6).
- `zarya_tts_last_error()` returns a thread-local message for the last failed
  call on the calling thread; the pointer is valid until the next FFI call on
  that thread. It is empty after success.
- Every entry point catches Rust panics and reports
  `ZARYA_TTS_ERR_PANIC`; unwinding never crosses the ABI boundary.

## Parameters

`zarya_tts_params` is a plain C struct. Always initialize it with
`zarya_tts_params_init()` or `zarya_tts_params_init_low_latency()` so that
`struct_size` matches `sizeof(zarya_tts_params)`. `zarya_tts_stream_new()`
accepts either the current `struct_size` or the legacy 0.1 layout size (64
bytes on 64-bit targets and 52 on 32-bit targets, fields through `reserved[4]`); a legacy caller gets
neutral persona defaults for all appended fields. Any other smaller/partial
`struct_size` is rejected with `ZARYA_TTS_ERR_INVALID`. Sizes at least as
large as the current struct are read using the current prefix.

The size-aware `zarya_tts_params_init_sized()` function accepts a pointer, its
allocated size and a low-latency flag. Call it for legacy-sized buffers. The unsized initializers
require storage for the current struct.

Defaults: rate 1.0, pitch 1.0, tone 0.0, volume 1.0, chunk 512 samples,
jobs 1, neutral persona (`preset`/`persona` NULL, `flags` 0, pitch_semitones
0.0, formant_scale 1.0, EQ gains 0.0 dB, breath_db 0.0 disabled, pause_scale
1.0). Low-latency defaults to chunk 256 samples. `voice` is currently
informational (the opened pack selects its voice); `dict_path` points to an
optional dictionary file or directory. Values are clamped server-side to the
ranges below.

| field | default | clamps | notes |
|---|---|---|---|
| `rate` | 1.0 | [0.4, 4.0] | existing speech rate; composes with preset pause scaling |
| `pitch` | 1.0 | [0.5, 2.0] | existing pitch multiplier |
| `tone` | 0.0 | [-1.0, 1.0] | existing spectral tilt |
| `volume` | 1.0 | [0.0, 4.0] | linear gain before soft limiter; 0 mutes |
| `chunk_samples` | 512 / 256 | [64, 65536] | callback chunk size |
| `jobs` | 1 | >=1 | parallel sentence hint |
| `preset` | NULL | canonical/alias names | timbre preset; wins over `persona` |
| `persona` | NULL | canonical/alias names | alias for `preset`, used only when `preset` is NULL/empty |
| `flags` | 0 | `ZARYA_TTS_PARAM_*` | force explicit style-field overrides |
| `pitch_semitones` | 0.0 | [-5.0, 7.0] | added to pitch/contour and preset pitch |
| `formant_scale` | 1.0 | [0.90, 1.10] | spectral-envelope frequency-axis warp |
| `eq_low_db` | 0.0 | [-3.0, 3.0] | low shelf ~200 Hz |
| `eq_presence_db` | 0.0 | [-2.5, 2.5] | peaking EQ ~3 kHz, Q 1.2 |
| `eq_high_db` | 0.0 | [-3.0, 3.0] | high shelf ~5 kHz |
| `breath_db` | 0.0 | 0 or [-30.0, -12.0] | negative dB relative to voiced RMS; 0/non-negative disables |
| `pause_scale` | 1.0 | [0.5, 1.5] | scales inter-phrase and sentence pauses |

Non-finite style values and non-positive factors fall back to neutral
defaults. `zarya_tts_stream_new()` validates `preset`/`persona`; an unknown
name returns `ZARYA_TTS_ERR_INVALID` with `zarya_tts_last_error()` containing
`unknown preset '<name>' (available: ...)`. Presets come from the 12 built-ins
and any optional pack-defined personas (see `VOICE_PACK.md`); `--list-presets`
/ `zarya_tts_preset_names()` expose the canonical built-ins
(`neutral,warm,bright,soft,young,deep,radio,resonant,whisper,velvet,warmbreath,softlow`).
Aliases: `none`/`default`->`neutral`, `youthful`->`young`, `smooth`->`velvet`,
`warm+breath`/`warm-breath`/`warm_breath`->`warmbreath`,
`soft+low`/`soft-low`/`soft_low`->`softlow`.

### Style override precedence

After the named preset is applied, an explicit style field overrides the
corresponding preset field when its value is non-neutral or when its
`flags` bit is set. The flag bit forces an explicit value, including the
neutral default (for example `preset="warm"` plus
`ZARYA_TTS_PARAM_FORMANT_SET` and `formant_scale=1.0` keeps warm EQ/breath/
pitch but disables warm's formant warp). Bits:

- `ZARYA_TTS_PARAM_FORMANT_SET` `0x1`
- `ZARYA_TTS_PARAM_EQ_LOW_SET` `0x2`
- `ZARYA_TTS_PARAM_EQ_PRESENCE_SET` `0x4`
- `ZARYA_TTS_PARAM_EQ_HIGH_SET` `0x8`
- `ZARYA_TTS_PARAM_BREATH_SET` `0x10`
- `ZARYA_TTS_PARAM_PAUSE_SET` `0x20`
- `ZARYA_TTS_PARAM_PITCH_SEMITONES_SET` `0x40`

Reserved flag bits should be zero. `pitch_semitones` composes additively with
`pitch` and the chosen preset when not overridden; explicit non-zero values
override a preset's pitch field.

## Preset listing

`zarya_tts_preset_names()` returns a static comma-separated string of the 12
canonical built-in preset names (aliases are accepted by `preset`/`persona`;
pack-defined persona names are available through the engine/CLI listing and
validation error message). The returned pointer is static and must not be
freed.

## DSP chain

For each phrase: selection/joining -> formant warp (pre-PSOLA) -> TD-PSOLA
F0/duration (including pitch_semitones) -> breath noise mix -> EQ biquads ->
tone/volume/soft limiter -> PCM chunks. The chain is deterministic, preserves
callbacks/cancellation/streaming chunk invariance and keeps output peaks
below full scale (absolute peak at most 24000 in S16). Neutral bypasses every style
stage. Pack-defined presets are validated when the engine opens the pack
(`presets.toml`; malformed/out-of-range values fail `zarya_tts_engine_new` with
`ZARYA_TTS_ERR_SYNTH` and an error naming the file/line).

## Handles and lifetimes

- `zarya_tts_engine *` is opaque. `zarya_tts_engine_new(NULL, ...)` searches
  default pack locations. `zarya_tts_engine_voice_name`, `_pack_version` and
  `_sample_rate` return borrowed values: strings stay valid while the engine
  handle is alive, and may be NULL for a NULL engine.
- `zarya_tts_stream *` holds a reference to the engine internally, so the
  stream stays valid if the engine handle is freed first. Free each handle
  exactly once; `*_free(NULL)` is a no-op.
- `zarya_tts_string_free()` releases strings returned through `char **`
  out-pointers (`zarya_tts_list_voices`).

## Streaming and cancellation

- `zarya_tts_pcm_callback(const int16_t *samples, size_t sample_count,
  uint32_t sample_rate, void *userdata)` receives a borrowed mono S16LE slice
  valid only during the call. Return non-zero to continue, zero to cancel.
- `zarya_tts_stream_synthesize()` is synchronous. While callbacks run, another
  thread may call `zarya_tts_stream_cancel(stream)`; cancellation is observed
  at phone boundaries during selection/assembly, between DSP stages and
  before each emitted chunk.
- A stream can only run one synthesis at a time; a concurrent call returns
  `ZARYA_TTS_ERR_BUSY`. After `OK` or `ERR_CANCELLED` the stream may be reused
  for another text.
- `zarya_tts_synthesize()` is a one-shot convenience wrapper (create stream,
  synthesize, free stream).

## Voice listing

`zarya_tts_list_voices(pack_root, &json)` scans `pack_root` (or its immediate
subdirectories) for `meta.tsv`. A `NULL` root scans `ZARYA_VOICE_DIR` and
`VOICEGO_VOICES_DIR`. The result is a JSON array of objects with `name`,
`language`, `sample_rate`, `version` and `path`. Call `zarya_tts_string_free`
on the returned string.

## C example

See `tests/c/abi_smoke.c`. Build and run with:

```sh
cc -O2 -Wall -Wextra -I include tests/c/abi_smoke.c \
  -L target/release -lzarya_tts -Wl,-rpath,"$PWD/target/release" \
  -lm -lpthread -ldl -o abi_smoke
./abi_smoke /path/to/pack
```
