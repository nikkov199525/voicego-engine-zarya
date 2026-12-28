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

/* Explicit style-field override bits for zarya_tts_params.flags.  A
 * non-neutral style field overrides the named preset even without its flag;
 * the matching bit forces an explicit value, including the neutral default. */
#define ZARYA_TTS_PARAM_FORMANT_SET        0x1u
#define ZARYA_TTS_PARAM_EQ_LOW_SET         0x2u
#define ZARYA_TTS_PARAM_EQ_PRESENCE_SET    0x4u
#define ZARYA_TTS_PARAM_EQ_HIGH_SET        0x8u
#define ZARYA_TTS_PARAM_BREATH_SET         0x10u
#define ZARYA_TTS_PARAM_PAUSE_SET          0x20u
#define ZARYA_TTS_PARAM_PITCH_SEMITONES_SET 0x40u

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
    uint32_t struct_size;   /* sizeof(zarya_tts_params), or legacy v0.1 size */
    const char *voice;      /* optional, NULL selects the pack voice */
    const char *dict_path;  /* optional dictionary file or directory */
    float rate;             /* 1.0 default, clamped to [0.4, 4.0] */
    float pitch;            /* 1.0 default, clamped to [0.5, 2.0] */
    float tone;             /* 0.0 default, [-1.0, 1.0] */
    float volume;           /* 1.0 default, [0.0, 4.0] */
    uint32_t chunk_samples; /* callback chunk, default 512, low-latency 256 */
    uint32_t jobs;          /* reserved parallel hint, default 1 */
    uint32_t reserved[4];   /* must be zero */
    /* Fields below were appended in 0.2.0 with backward-compatible
     * struct_size handling: callers built against the 0.1 header (smaller
     * struct_size) still work and receive neutral persona defaults. */
    uint32_t flags;          /* ZARYA_TTS_PARAM_* override bits */
    const char *preset;      /* timbre preset/persona; NULL/"" = neutral */
    const char *persona;     /* alias for preset, used when preset NULL/"" */
    float pitch_semitones;   /* 0.0 default, clamped [-5.0, 7.0] */
    float formant_scale;     /* 1.0 default, clamped [0.90, 1.10] */
    float eq_low_db;         /* 0.0 default, low shelf ~200 Hz, [-3.0, 3.0] */
    float eq_presence_db;    /* 0.0 default, peak ~3 kHz, [-2.5, 2.5] */
    float eq_high_db;        /* 0.0 default, high shelf ~5 kHz, [-3.0, 3.0] */
    float breath_db;         /* 0.0 off; negative dB rel. voiced RMS, [-30,-12] */
    float pause_scale;       /* 1.0 default, clamped [0.5, 1.5] */
} zarya_tts_params;

uint32_t zarya_tts_abi_version(void);
const char *zarya_tts_version(void);
/* Comma-separated canonical built-in preset names as a static string:
 * neutral,warm,bright,soft,young,deep,radio,resonant,whisper,velvet,
 * warmbreath,softlow (aliases are accepted by preset/persona). */
const char *zarya_tts_preset_names(void);
/* Last error message on the calling thread (valid until the next FFI call). */
const char *zarya_tts_last_error(void);

void zarya_tts_params_init(zarya_tts_params *params);
void zarya_tts_params_init_low_latency(zarya_tts_params *params);
/* Size-aware initializer for the legacy and current published layouts. */
int zarya_tts_params_init_sized(void *params, size_t size, int low_latency);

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
