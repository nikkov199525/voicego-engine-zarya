#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "zarya_tts.h"

typedef struct {
    uint64_t chunks;
    uint64_t samples;
    int stop_after;
} State;

static int on_pcm(const int16_t *samples, size_t n, uint32_t sr, void *ud) {
    State *s = (State *)ud;
    if (!samples || (sr != 22050 && sr != 0)) return 0;
    s->chunks++;
    s->samples += n;
    if (s->stop_after > 0 && (int)s->chunks >= s->stop_after) return 0;
    return 1;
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
    zarya_tts_params_init_low_latency(&params);
    zarya_tts_stream *stream = NULL;
    rc = zarya_tts_stream_new(engine, &params, &stream);
    if (rc != ZARYA_TTS_OK) {
        fprintf(stderr, "stream_new rc=%d\n", rc);
        return 1;
    }
    State st = {0, 0, 0};
    rc = zarya_tts_stream_synthesize(stream, "Привет, как дела?", on_pcm, &st);
    if (rc != ZARYA_TTS_OK || st.chunks < 2 || st.samples < 20000) {
        fprintf(stderr, "stream rc=%d chunks=%llu samples=%llu\n",
                rc, (unsigned long long)st.chunks, (unsigned long long)st.samples);
        return 1;
    }
    printf("stream chunks=%llu samples=%llu\n",
           (unsigned long long)st.chunks, (unsigned long long)st.samples);

    State cancel_st = {0, 0, 2};
    rc = zarya_tts_stream_synthesize(stream, "Привет, как дела?", on_pcm, &cancel_st);
    if (rc != ZARYA_TTS_ERR_CANCELLED) {
        fprintf(stderr, "cancel rc=%d\n", rc);
        return 1;
    }
    zarya_tts_stream_free(stream);
    zarya_tts_engine_free(engine);
    puts("abi_smoke ok");
    return 0;
}
