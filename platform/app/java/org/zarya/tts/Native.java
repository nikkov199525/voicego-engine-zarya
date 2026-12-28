package org.zarya.tts;

import java.nio.charset.StandardCharsets;

final class Native {
    static { System.loadLibrary("zarya_jni"); }

    interface Sink {
        boolean feed(byte[] data, int length);
    }

    static byte[] utf8(String value) {
        if ("\0".equals(value)) value = "нулевой символ";
        return (value.replace('\0', ' ') + "\0").getBytes(StandardCharsets.UTF_8);
    }

    static native long open(byte[] root, byte[] voice, int fd, long offset, long size);
    static native void cancel(long handle);
    static native void close(long handle);
    static native int speak(long handle, byte[] text, float rate, float pitch,
                            float volume, byte[] preset, Sink sink);
}
