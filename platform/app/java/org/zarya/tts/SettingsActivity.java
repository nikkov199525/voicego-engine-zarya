package org.zarya.tts;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.Typeface;
import android.os.Bundle;
import android.speech.tts.TextToSpeech;
import android.view.View;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Spinner;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;

public final class SettingsActivity extends Activity {
    private static final String[] PRESETS = {"neutral", "warm", "bright", "soft", "young", "deep",
            "radio", "resonant", "whisper", "velvet", "warmbreath", "softlow"};
    private static final String[] NAMES = {"Нейтральный", "Тёплый", "Яркий", "Мягкий", "Молодой",
            "Глубокий", "Радио", "Резонансный", "Шёпот", "Бархатный", "Тёплый с придыханием", "Мягкий низкий"};
    private Catalog catalog;
    private LinearLayout layout;
    private TextView status;
    private Button preview;
    private TextToSpeech tts;
    private boolean ready;

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private TextView label(String text, int size, boolean bold) {
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(size);
        view.setTextColor(Color.rgb(20, 66, 65));
        view.setPadding(0, dp(12), 0, dp(6));
        if (bold) view.setTypeface(Typeface.DEFAULT_BOLD);
        layout.addView(view);
        return view;
    }

    private Button button(String text, View.OnClickListener action) {
        Button view = new Button(this);
        view.setAllCaps(false);
        view.setText(text);
        view.setMinHeight(dp(52));
        view.setOnClickListener(action);
        layout.addView(view);
        return view;
    }

    private void selector(String title, String key, List<String> ids, List<String> names, String selected) {
        TextView titleView = label(title, 18, true);
        Spinner spinner = new Spinner(this);
        spinner.setId(View.generateViewId());
        titleView.setLabelFor(spinner.getId());
        spinner.setMinimumHeight(dp(52));
        ArrayAdapter<String> adapter = new ArrayAdapter<>(this,
                android.R.layout.simple_spinner_item, names);
        adapter.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
        spinner.setAdapter(adapter);
        spinner.setSelection(Math.max(0, ids.indexOf(selected)));
        spinner.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override public void onItemSelected(AdapterView<?> parent, View v, int pos, long unused) {
                catalog.settings.edit().putString(key, ids.get(pos)).apply();
            }
            @Override public void onNothingSelected(AdapterView<?> parent) {}
        });
        layout.addView(spinner);
    }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        catalog = new Catalog(this);
        ScrollView scroll = new ScrollView(this);
        layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setPadding(dp(22), dp(28), dp(22), dp(24));
        scroll.addView(layout);
        setContentView(scroll);
        render();
        connect();
    }

    private void connect() {
        ready = false;
        preview.setEnabled(false);
        if (tts != null) tts.shutdown();
        if (catalog.selected() == null) return;
        tts = new TextToSpeech(this, code -> runOnUiThread(() -> {
            if (isDestroyed() || tts == null) return;
            ready = code == TextToSpeech.SUCCESS;
            preview.setEnabled(ready);
            if (!ready) status.setText("Сервис Zarya недоступен");
        }), getPackageName());
    }

    private void render() {
        layout.removeAllViews();
        label("Zarya", 32, true);
        label("Русский синтез речи", 17, false);
        List<String> voices = catalog.installed();
        if (!voices.isEmpty()) {
            List<String> names = new ArrayList<>();
            for (String id : voices) names.add(catalog.spec(id).optString("name"));
            selector("Голос", "voice", voices, names, catalog.selected());
            selector("Тембр", "preset", java.util.Arrays.asList(PRESETS),
                    java.util.Arrays.asList(NAMES), catalog.preset());
        }
        preview = button("Послушать голос", v -> play());
        preview.setEnabled(ready);
        button("Настройки синтеза речи Android", v -> {
            Intent intent = new Intent("com.android.settings.TTS_SETTINGS");
            if (intent.resolveActivity(getPackageManager()) != null) startActivity(intent);
            else startActivity(new Intent(android.provider.Settings.ACTION_SETTINGS));
        });
        status = label("", 16, false);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
    }

    private void play() {
        for (android.speech.tts.Voice voice : tts.getVoices()) {
            if (voice.getName().equals(catalog.selected())) {
                if (tts.setVoice(voice) == TextToSpeech.SUCCESS &&
                        tts.speak(VoiceDataActivity.SAMPLE, TextToSpeech.QUEUE_FLUSH, null, "preview")
                                == TextToSpeech.SUCCESS) return;
            }
        }
        status.setText("Не удалось воспроизвести образец");
    }

    @Override public void onDestroy() {
        if (tts != null) tts.shutdown();
        super.onDestroy();
    }
}

