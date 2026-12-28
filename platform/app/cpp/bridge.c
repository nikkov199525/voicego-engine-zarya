#include <jni.h>
#include <stdint.h>
#include <stdlib.h>
#include "speech.h"

typedef struct {
    JNIEnv *env;
    jobject sink;
    jmethodID feed;
    jbyteArray buffer;
    jsize capacity;
} Audio;

static int send_pcm(void *data, const int16_t *samples, size_t count) {
    Audio *audio = data;
    JNIEnv *env = audio->env;
    jsize length = (jsize)(count * sizeof(int16_t));
    if (length > audio->capacity) {
        if (audio->buffer) (*env)->DeleteLocalRef(env, audio->buffer);
        audio->buffer = (*env)->NewByteArray(env, length);
        if (!audio->buffer) return 1;
        audio->capacity = length;
    }
    (*env)->SetByteArrayRegion(env, audio->buffer, 0, length, (const jbyte *)samples);
    if ((*env)->ExceptionCheck(env)) return 1;
    jboolean ok = (*env)->CallBooleanMethod(env, audio->sink, audio->feed, audio->buffer, length);
    return (*env)->ExceptionCheck(env) || !ok;
}

JNIEXPORT jlong JNICALL Java_org_zarya_tts_Native_open(
        JNIEnv *env, jclass cls, jbyteArray root, jbyteArray voice, jint fd, jlong offset, jlong size) {
    jbyte *dir = (*env)->GetByteArrayElements(env, root, NULL);
    if (!dir) return 0;
    jbyte *id = (*env)->GetByteArrayElements(env, voice, NULL);
    Handle *handle = NULL;
    if (id) {
        handle = tts_open_asset((const char *)dir, (const char *)id, fd, offset, size);
        (*env)->ReleaseByteArrayElements(env, voice, id, JNI_ABORT);
    }
    (*env)->ReleaseByteArrayElements(env, root, dir, JNI_ABORT);
    return (jlong)(intptr_t)handle;
}

JNIEXPORT void JNICALL Java_org_zarya_tts_Native_close(JNIEnv *env, jclass cls, jlong handle) {
    tts_close((Handle *)(intptr_t)handle);
}

JNIEXPORT void JNICALL Java_org_zarya_tts_Native_cancel(JNIEnv *env, jclass cls, jlong handle) {
    tts_cancel((Handle *)(intptr_t)handle);
}

JNIEXPORT jint JNICALL Java_org_zarya_tts_Native_speak(
        JNIEnv *env, jclass cls, jlong handle, jbyteArray text, jfloat rate, jfloat pitch,
        jfloat volume, jbyteArray preset, jobject sink) {
    jclass type = (*env)->GetObjectClass(env, sink);
    jmethodID feed = (*env)->GetMethodID(env, type, "feed", "([BI)Z");
    if (!feed) return -1;
    Audio audio = {env, sink, feed, NULL, 0};
    jbyte *input = (*env)->GetByteArrayElements(env, text, NULL);
    if (!input) return -1;
    jbyte *style = (*env)->GetByteArrayElements(env, preset, NULL);
    int status = -1;
    if (style) {
        status = tts_speak((Handle *)(intptr_t)handle, (const char *)input, rate, pitch, volume,
                          (const char *)style, send_pcm, &audio);
        (*env)->ReleaseByteArrayElements(env, preset, style, JNI_ABORT);
    }
    (*env)->ReleaseByteArrayElements(env, text, input, JNI_ABORT);
    return status;
}

