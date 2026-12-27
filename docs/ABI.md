# C ABI v1 (`zarya_tts_*`)

Header: `include/zarya_tts.h`. Link against `libzarya_tts.so` or
`libzarya_tts.a` produced by `cargo build --release`.

## Versioning and errors

- `zarya_tts_abi_version()` returns `1`; `ZARYA_TTS_ABI_VERSION` in the header
  must match when compiled against this library.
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
`struct_size` matches `sizeof(zarya_tts_params)`; mismatch is rejected with
`ZARYA_TTS_ERR_INVALID`. Defaults: rate 1.0, pitch 1.0, tone 0.0, volume 1.0,
chunk 512 samples, jobs 1. Low-latency defaults to chunk 256 samples.
`voice` is currently informational (the opened pack selects its voice);
`dict_path` points to an optional dictionary file or directory. Values are
clamped server-side to the ranges in `VOICE_PACK.md`/README.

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
  at phone boundaries during selection/assembly and before each emitted chunk.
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
