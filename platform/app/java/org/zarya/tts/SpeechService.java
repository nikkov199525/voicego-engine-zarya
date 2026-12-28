package org.zarya.tts;

import android.media.AudioFormat;
import android.speech.tts.SynthesisCallback;
import android.speech.tts.SynthesisRequest;
import android.speech.tts.TextToSpeech;
import android.speech.tts.TextToSpeechService;
import android.speech.tts.Voice;
import android.util.Log;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;

public final class SpeechService extends TextToSpeechService {
    private final Object lock = new Object();
    private final Object synthesis = new Object();
    private final AtomicBoolean stopped = new AtomicBoolean();
    private Catalog catalog;
    private String current;
    private long handle;

    @Override public void onCreate() {
        catalog = new Catalog(this);
        super.onCreate();
    }

    @Override protected String[] onGetLanguage() {
        return new String[]{"rus", "RUS", ""};
    }

    @Override protected int onIsLanguageAvailable(String lang, String country, String variant) {
        boolean english = "eng".equals(lang) || "en".equals(lang);
        if (!english && !"rus".equals(lang) && !"ru".equals(lang)) return TextToSpeech.LANG_NOT_SUPPORTED;
        if (catalog.installed().isEmpty()) return TextToSpeech.LANG_MISSING_DATA;
        if (english) return TextToSpeech.LANG_AVAILABLE;
        return "RUS".equals(country) || "RU".equals(country)
                ? TextToSpeech.LANG_COUNTRY_AVAILABLE : TextToSpeech.LANG_AVAILABLE;
    }

    @Override protected int onLoadLanguage(String lang, String country, String variant) {
        return onIsLanguageAvailable(lang, country, variant);
    }

    @Override public List<Voice> onGetVoices() {
        List<Voice> result = new ArrayList<>();
        for (String id : catalog.installed()) {
            result.add(new Voice(id, Locale.forLanguageTag("ru-RU"), Voice.QUALITY_HIGH,
                    Voice.LATENCY_NORMAL, false, Collections.emptySet()));
            result.add(new Voice(id + "-en", Locale.forLanguageTag("en-US"), Voice.QUALITY_NORMAL,
                    Voice.LATENCY_NORMAL, false, Collections.emptySet()));
        }
        return result;
    }

    @Override public String onGetDefaultVoiceNameFor(String lang, String country, String variant) {
        if (onIsLanguageAvailable(lang, country, variant) < 0) return null;
        String id = catalog.selected();
        return "eng".equals(lang) || "en".equals(lang) ? id + "-en" : id;
    }

    @Override public int onIsValidVoiceName(String voice) {
        return voice != null && catalog.installed().contains(packId(voice)) ? TextToSpeech.SUCCESS : TextToSpeech.ERROR;
    }

    private String packId(String voice) {
        return voice.endsWith("-en") ? voice.substring(0, voice.length() - 3) : voice;
    }

    @Override public int onLoadVoice(String voice) {
        return onIsValidVoiceName(voice);
    }

    @Override protected void onStop() {
        synchronized (lock) {
            stopped.set(true);
            if (handle != 0) Native.cancel(handle);
        }
    }

    @Override public void onDestroy() {
        onStop();
        synchronized (synthesis) {
            synchronized (lock) {
                if (handle != 0) Native.close(handle);
                handle = 0;
            }
        }
        super.onDestroy();
    }

    private boolean open(String id) {
        synchronized (lock) {
            if (id.equals(current) && handle != 0) return true;
            if (handle != 0) Native.close(handle);
            handle = 0;
            current = null;
        }
        long next = catalog.open(id);
        synchronized (lock) {
            handle = next;
            current = id;
        }
        return next != 0;
    }

    @Override protected void onSynthesizeText(SynthesisRequest request, SynthesisCallback callback) {
        synchronized (synthesis) {
            stopped.set(false);
            String voice = request.getVoiceName();
            if (voice == null || voice.isEmpty()) voice = catalog.selected();
            if (voice == null || onIsValidVoiceName(voice) != TextToSpeech.SUCCESS || !open(packId(voice))) {
                callback.error(TextToSpeech.ERROR_NOT_INSTALLED_YET);
                callback.done();
                return;
            }
            if (stopped.get() || callback.start(22050, AudioFormat.ENCODING_PCM_16BIT, 1)
                    != TextToSpeech.SUCCESS) return;
            try {
                int limit = callback.getMaxBufferSize() & ~1;
                if (limit == 0) throw new IllegalStateException("PCM buffer too small");
                int status = Native.speak(handle, Native.utf8(request.getCharSequenceText().toString()),
                        request.getSpeechRate() / 100f, request.getPitch() / 100f,
                        request.getParams().getFloat(TextToSpeech.Engine.KEY_PARAM_VOLUME, 1f),
                        Native.utf8(catalog.preset()), (data, length) -> {
                            for (int offset = 0; offset < length; offset += limit) {
                                if (stopped.get() || callback.audioAvailable(data, offset,
                                        Math.min(limit, length - offset)) != TextToSpeech.SUCCESS) return false;
                            }
                            return !stopped.get();
                        });
                if (status != 0 && !stopped.get()) callback.error(TextToSpeech.ERROR_SYNTHESIS);
            } catch (RuntimeException error) {
                Log.e("Zarya", "Synthesis failure", error);
                callback.error(TextToSpeech.ERROR_SYNTHESIS);
            } finally {
                if (!stopped.get()) callback.done();
            }
        }
    }
}

