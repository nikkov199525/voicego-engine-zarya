package org.zarya.tts;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.speech.tts.TextToSpeech.Engine;
import java.util.ArrayList;

public final class VoiceDataActivity extends Activity {
    static final String SAMPLE = "Здравствуйте! Это проверка русского синтеза речи Zarya.";

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        Intent data = new Intent();
        if (Engine.ACTION_GET_SAMPLE_TEXT.equals(getIntent().getAction())) {
            data.putExtra(Engine.EXTRA_SAMPLE_TEXT, SAMPLE);
            setResult(RESULT_OK, data);
        } else {
            boolean ready = !new Catalog(this).installed().isEmpty();
            ArrayList<String> languages = new ArrayList<>();
            languages.add("rus-RUS");
            languages.add("eng-USA");
            data.putStringArrayListExtra(ready ? Engine.EXTRA_AVAILABLE_VOICES
                    : Engine.EXTRA_UNAVAILABLE_VOICES, languages);
            setResult(ready ? Engine.CHECK_VOICE_DATA_PASS : Engine.CHECK_VOICE_DATA_FAIL, data);
        }
        finish();
    }
}
