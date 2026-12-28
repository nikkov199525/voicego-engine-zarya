#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct Handle Handle;
typedef int32_t (*PcmCallback)(void *, const int16_t *, size_t);

/* UTF-8 strings. Each handle supports a single synthesis at a time.
   Cancel may run concurrently. Close only after all users have returned. */
Handle *tts_open(const char *root, const char *voice);
#ifdef __ANDROID__
Handle *tts_open_asset(const char *root, const char *voice, int32_t fd, uint64_t offset, uint64_t size);
#endif
void tts_close(Handle *handle);
void tts_cancel(const Handle *handle);
/* Mono 22050 Hz. Callback receives a borrowed buffer. Nonzero stops speech.
   Returns 0 on success, 1 on cancellation, -1 on failure. */
int32_t tts_speak(const Handle *handle, const char *text, float rate, float pitch,
                 float volume, const char *preset, PcmCallback callback, void *data);

