/* Zarya TTS engine — stable C ABI v1 (voice sonya).
 *
 * Strings returned via out-pointers (char **) are owned by the caller and
 * released with zarya_tts_string_free(). Strings returned as const char * are
 * borrowed and remain valid while the owning engine handle is alive. Audio
 * callbacks receive borrowed signed 16-bit mono PCM valid only during the
 * callback; return non-zero to continue or zero to cancel. The stream handle
 * supports concurrent cancellation from another thread via
 * zarya_tts_stream_cancel().
 */
#ifndef ZARYA_TTS_H
#define ZARYA_TTS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ZARYA_TTS_ABI_VERSION 1u

enum {
    ZARYA_TTS_OK = 0,
    ZARYA_TTS_ERR_INVALID = -1,
    ZARYA_TTS_ERR_IO = -2,
    ZARYA_TTS_ERR_SYNTH = -3,
    ZARYA_TTS_ERR_CANCELLED = -4,
    ZARYA_TTS_ERR_BUSY = -5,
    ZARYA_TTS_ERR_PANIC = -6
};

typedef struct zarya_tts_engine zarya_tts_engine;
typedef struct zarya_tts_stream zarya_tts_stream;

/* PCM callback: samples are mono int16; return 0 to cancel synthesis. */
typedef int (*zarya_tts_pcm_callback)(
    const int16_t *samples,
    size_t sample_count,
    uint32_t sample_rate,
    void *userdata);

typedef struct zarya_tts_params {
    uint32_t struct_size;   /* must equal sizeof(zarya_tts_params) */
    const char *voice;      /* optional, NULL selects the pack voice */
    const char *dict_path;  /* optional dictionary file or directory */
    float rate;             /* 1.0 default, clamped to [0.4, 4.0] */
    float pitch;            /* 1.0 default, clamped to [0.5, 2.0] */
    float tone;             /* 0.0 default, [-1.0, 1.0] */
    float volume;           /* 1.0 default, [0.0, 4.0] */
    uint32_t chunk_samples; /* callback chunk, default 512, low-latency 256 */
    uint32_t jobs;          /* reserved parallel hint, default 1 */
    uint32_t reserved[4];   /* must be zero */
} zarya_tts_params;

uint32_t zarya_tts_abi_version(void);
const char *zarya_tts_version(void);
/* Last error message on the calling thread (valid until the next FFI call). */
const char *zarya_tts_last_error(void);

void zarya_tts_params_init(zarya_tts_params *params);
void zarya_tts_params_init_low_latency(zarya_tts_params *params);

/* Open a pack directory, or pass NULL to search default voice locations. */
int zarya_tts_engine_new(const char *pack_dir, zarya_tts_engine **out_engine);
void zarya_tts_engine_free(zarya_tts_engine *engine);
const char *zarya_tts_engine_voice_name(const zarya_tts_engine *engine);
const char *zarya_tts_engine_pack_version(const zarya_tts_engine *engine);
uint32_t zarya_tts_engine_sample_rate(const zarya_tts_engine *engine);

/* Return a JSON array of packs found in pack_root (or default roots if NULL).
 * Release *out_json with zarya_tts_string_free(). */
int zarya_tts_list_voices(const char *pack_root, char **out_json);
void zarya_tts_string_free(char *s);

int zarya_tts_stream_new(const zarya_tts_engine *engine,
                         const zarya_tts_params *params,
                         zarya_tts_stream **out_stream);
void zarya_tts_stream_free(zarya_tts_stream *stream);
int zarya_tts_stream_synthesize(zarya_tts_stream *stream,
                                const char *text_utf8,
                                zarya_tts_pcm_callback callback,
                                void *userdata);
void zarya_tts_stream_cancel(zarya_tts_stream *stream);

/* One-shot convenience wrapper: create stream, synthesize, free stream. */
int zarya_tts_synthesize(const zarya_tts_engine *engine,
                         const char *text_utf8,
                         const zarya_tts_params *params,
                         zarya_tts_pcm_callback callback,
                         void *userdata);

#ifdef __cplusplus
}
#endif

#endif /* ZARYA_TTS_H */
