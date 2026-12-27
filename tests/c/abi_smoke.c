#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "zarya_tts.h"

typedef struct {
    uint64_t chunks;
    uint64_t samples;
    uint64_t hash;
    int peak;
    int stop_after;
} State;

/* Legacy 0.1 parameter layout, accepted for backward compatibility. */
typedef struct {
    uint32_t struct_size;
    const char *voice;
    const char *dict_path;
    float rate;
    float pitch;
    float tone;
    float volume;
    uint32_t chunk_samples;
    uint32_t jobs;
    uint32_t reserved[4];
} zarya_tts_params_v01;

static int on_pcm(const int16_t *samples, size_t n, uint32_t sr, void *ud) {
    State *s = (State *)ud;
    if (!samples || (sr != 22050 && sr != 0)) return 0;
    s->chunks++;
    s->samples += n;
    for (size_t i = 0; i < n; i++) {
        int v = samples[i];
        int a = v < 0 ? -v : v;
        if (a > s->peak) s->peak = a;
        s->hash ^= (uint64_t)(uint16_t)samples[i];
        s->hash *= 1099511628211ull;
    }
    if (s->stop_after > 0 && (int)s->chunks >= s->stop_after) return 0;
    return 1;
}

static int synth_hash(zarya_tts_engine *engine, const char *text,
                      const zarya_tts_params *params, uint64_t *hash,
                      uint64_t *samples, int *peak, int cancel_after) {
    zarya_tts_stream *stream = NULL;
    int rc = zarya_tts_stream_new(engine, params, &stream);
    if (rc != ZARYA_TTS_OK) return rc;
    State st = {0, 0, 1469598103934665603ull, 0, cancel_after};
    rc = zarya_tts_stream_synthesize(stream, text, on_pcm, &st);
    zarya_tts_stream_free(stream);
    if (rc == ZARYA_TTS_OK) {
        if (hash) *hash = st.hash;
        if (samples) *samples = st.samples;
        if (peak) *peak = st.peak;
    }
    return rc;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s PACK_DIR\n", argv[0]);
        return 2;
    }
    if (zarya_tts_abi_version() != ZARYA_TTS_ABI_VERSION) {
        fprintf(stderr, "ABI mismatch\n");
        return 1;
    }
    printf("version=%s\n", zarya_tts_version());
    const char *presets = zarya_tts_preset_names();
    const char *required[] = {
        "neutral", "warm", "bright", "soft", "young", "deep",
        "radio", "resonant", "whisper", "velvet", "warmbreath", "softlow"
    };
    for (size_t i = 0; i < sizeof(required) / sizeof(required[0]); i++) {
        if (!strstr(presets, required[i])) {
            fprintf(stderr, "preset_names missing %s: %s\n", required[i], presets);
            return 1;
        }
    }
    zarya_tts_engine *engine = NULL;
    int rc = zarya_tts_engine_new(argv[1], &engine);
    if (rc != ZARYA_TTS_OK) {
        fprintf(stderr, "engine_new rc=%d err=%s\n", rc, zarya_tts_last_error());
        return 1;
    }
    printf("voice=%s sr=%u pack=%s\n",
           zarya_tts_engine_voice_name(engine),
           zarya_tts_engine_sample_rate(engine),
           zarya_tts_engine_pack_version(engine));
    char *json = NULL;
    rc = zarya_tts_list_voices(argv[1], &json);
    if (rc != ZARYA_TTS_OK || !json || !strstr(json, "\"sonya\"")) {
        fprintf(stderr, "list_voices rc=%d json=%s\n", rc, json ? json : "(null)");
        return 1;
    }
    printf("voices=%s\n", json);
    zarya_tts_string_free(json);

    zarya_tts_params params;
    zarya_tts_params_init(&params);
    if (params.flags != 0 || params.preset != NULL || params.persona != NULL ||
        params.pitch_semitones != 0.0f || params.formant_scale != 1.0f ||
        params.eq_low_db != 0.0f || params.eq_presence_db != 0.0f ||
        params.eq_high_db != 0.0f || params.breath_db != 0.0f ||
        params.pause_scale != 1.0f) {
        fprintf(stderr, "params_init defaults are not neutral\n");
        return 1;
    }
    zarya_tts_params_init_low_latency(&params);
    if (params.chunk_samples != 256) {
        fprintf(stderr, "low_latency chunk=%u\n", params.chunk_samples);
        return 1;
    }

    const char *text = "Привет, как дела?";
    uint64_t neutral_hash = 0, neutral_samples = 0;
    int neutral_peak = 0;
    rc = synth_hash(engine, text, &params, &neutral_hash, &neutral_samples,
                    &neutral_peak, 0);
    if (rc != ZARYA_TTS_OK || neutral_samples < 20000 ||
        neutral_peak >= 32767) {
        fprintf(stderr, "neutral rc=%d samples=%llu peak=%d\n", rc,
                (unsigned long long)neutral_samples, neutral_peak);
        return 1;
    }

    const char *preset_names[] = {"warm", "bright", "whisper"};
    uint64_t hashes[3] = {0, 0, 0};
    for (size_t i = 0; i < 3; i++) {
        zarya_tts_params p = params;
        p.preset = preset_names[i];
        uint64_t samples = 0;
        int peak = 0;
        rc = synth_hash(engine, text, &p, &hashes[i], &samples, &peak, 0);
        if (rc != ZARYA_TTS_OK || samples < 20000 || peak >= 32767) {
            fprintf(stderr, "preset %s rc=%d samples=%llu peak=%d\n",
                    preset_names[i], rc, (unsigned long long)samples, peak);
            return 1;
        }
        if (hashes[i] == neutral_hash) {
            fprintf(stderr, "preset %s did not change output\n", preset_names[i]);
            return 1;
        }
        uint64_t again = 0;
        if (synth_hash(engine, text, &p, &again, NULL, NULL, 0) != ZARYA_TTS_OK ||
            again != hashes[i]) {
            fprintf(stderr, "preset %s is not deterministic\n", preset_names[i]);
            return 1;
        }
        printf("preset %s samples=%llu peak=%d hash=%016llx\n",
               preset_names[i], (unsigned long long)samples, peak,
               (unsigned long long)hashes[i]);
    }

    /* persona alias and preset precedence */
    {
        zarya_tts_params p = params;
        p.persona = "warm";
        uint64_t h = 0;
        rc = synth_hash(engine, text, &p, &h, NULL, NULL, 0);
        if (rc != ZARYA_TTS_OK || h != hashes[0]) {
            fprintf(stderr, "persona alias rc=%d\n", rc);
            return 1;
        }
        p.preset = "neutral";
        rc = synth_hash(engine, text, &p, &h, NULL, NULL, 0);
        if (rc != ZARYA_TTS_OK || h != neutral_hash) {
            fprintf(stderr, "preset did not win over persona rc=%d\n", rc);
            return 1;
        }
    }

    /* invalid preset fails stream_new listing available names */
    {
        zarya_tts_params p = params;
        p.preset = "definitely-not-a-preset";
        zarya_tts_stream *bad = NULL;
        rc = zarya_tts_stream_new(engine, &p, &bad);
        if (rc != ZARYA_TTS_ERR_INVALID || bad != NULL) {
            fprintf(stderr, "bad preset rc=%d\n", rc);
            return 1;
        }
        const char *err = zarya_tts_last_error();
        if (!strstr(err, "unknown preset") || !strstr(err, "neutral, warm")) {
            fprintf(stderr, "bad preset error: %s\n", err);
            return 1;
        }
    }

    /* explicit override bit forces a neutral style field back */
    {
        zarya_tts_params p = params;
        p.preset = "warm";
        p.formant_scale = 1.0f;
        p.flags = ZARYA_TTS_PARAM_FORMANT_SET;
        uint64_t h = 0;
        rc = synth_hash(engine, text, &p, &h, NULL, NULL, 0);
        if (rc != ZARYA_TTS_OK || h == hashes[0]) {
            fprintf(stderr, "formant override rc=%d\n", rc);
            return 1;
        }
    }

    /* legacy v0.1 params struct is accepted and renders neutral */
    {
        zarya_tts_params_v01 legacy;
        memset(&legacy, 0, sizeof(legacy));
        legacy.struct_size = (uint32_t)sizeof(legacy);
        legacy.rate = 1.0f;
        legacy.pitch = 1.0f;
        legacy.tone = 0.0f;
        legacy.volume = 1.0f;
        legacy.chunk_samples = 512;
        legacy.jobs = 1;
        uint64_t h = 0;
        if (sizeof(legacy) != 64) {
            fprintf(stderr, "unexpected legacy size %zu\n", sizeof(legacy));
            return 1;
        }
        rc = synth_hash(engine, text, (const zarya_tts_params *)&legacy, &h,
                        NULL, NULL, 0);
        if (rc != ZARYA_TTS_OK || h != neutral_hash) {
            fprintf(stderr, "legacy params rc=%d\n", rc);
            return 1;
        }
    }

    /* callback and pre-cancel cancellation still work */
    {
        zarya_tts_stream *stream = NULL;
        rc = zarya_tts_stream_new(engine, &params, &stream);
        if (rc != ZARYA_TTS_OK) {
            fprintf(stderr, "stream_new rc=%d\n", rc);
            return 1;
        }
        State cancel_st = {0, 0, 0, 0, 2};
        rc = zarya_tts_stream_synthesize(stream, text, on_pcm, &cancel_st);
        if (rc != ZARYA_TTS_ERR_CANCELLED || cancel_st.chunks != 2) {
            fprintf(stderr, "cancel rc=%d chunks=%llu\n", rc,
                    (unsigned long long)cancel_st.chunks);
            return 1;
        }
        zarya_tts_stream *bad = NULL;
        zarya_tts_params badp = params;
        badp.struct_size = 68;
        rc = zarya_tts_stream_new(engine, &badp, &bad);
        if (rc != ZARYA_TTS_ERR_INVALID) {
            fprintf(stderr, "partial struct_size rc=%d\n", rc);
            return 1;
        }
        zarya_tts_stream_free(stream);
    }

    zarya_tts_engine_free(engine);
    puts("abi_smoke ok");
    return 0;
}
