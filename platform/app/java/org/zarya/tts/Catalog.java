package org.zarya.tts;

import android.content.Context;
import android.content.res.AssetFileDescriptor;
import android.content.res.AssetManager;
import android.util.Log;
import java.io.FileOutputStream;
import android.content.SharedPreferences;
import android.os.Build;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import org.json.JSONException;
import org.json.JSONObject;

final class Catalog {
    final File root;
    private final AssetManager assets;
    final SharedPreferences settings;
    final JSONObject packs;
    final List<String> ids = new ArrayList<>();

    Catalog(Context context) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            context = context.createDeviceProtectedStorageContext();
        }
        root = new File(context.getFilesDir(), "embedded-1.2.0");
        assets = context.getAssets();
        settings = context.getSharedPreferences("speech", Context.MODE_PRIVATE);
        try (InputStream input = assets.open("catalog.json")) {
            ByteArrayOutputStream data = new ByteArrayOutputStream();
            byte[] buffer = new byte[4096];
            int n;
            while ((n = input.read(buffer)) != -1) data.write(buffer, 0, n);
            packs = new JSONObject(data.toString("UTF-8"));
            Iterator<String> keys = packs.keys();
            while (keys.hasNext()) ids.add(keys.next());
        } catch (IOException | JSONException error) {
            throw new IllegalStateException(error);
        }
    }

    JSONObject spec(String id) {
        return packs.optJSONObject(id);
    }

    List<String> installed() {
        return ids;
    }

    long open(String id) {
        if (!ids.contains(id)) return 0;
        String path = "voices/" + id + "/";
        File dir = new File(root, id);
        try {
            if (!dir.isDirectory() && !dir.mkdirs()) throw new IOException("Storage unavailable");
            List<String> metadata = new ArrayList<>();
            metadata.add("meta.tsv");
            metadata.add("unitdb.dat");
            String[] files = assets.list("voices/" + id);
            List<String> dictionaries = java.util.Arrays.asList("extra_stress.tsv", "stress.zlex", "yo.zlex");
            for (String extra : dictionaries) {
                if (files != null && java.util.Arrays.asList(files).contains(extra)) {
                    metadata.add(extra);
                } else {
                    File stale = new File(dir, extra);
                    if (stale.exists() && !stale.delete()) throw new IOException("Cannot refresh stress hints");
                }
            }
            for (String file : metadata) {
                File dest = new File(dir, file);
                boolean refresh = dictionaries.contains(file);
                if (dest.isFile() && !refresh) continue;
                File staging = File.createTempFile("metadata", ".part", dir);
                try {
                    try (InputStream input = assets.open(path + file);
                         FileOutputStream output = new FileOutputStream(staging)) {
                        byte[] buffer = new byte[65536];
                        int n;
                        while ((n = input.read(buffer)) != -1) output.write(buffer, 0, n);
                    }
                    if (!staging.renameTo(dest) && (refresh || !dest.isFile()))
                        throw new IOException("Metadata unavailable");
                } finally {
                    staging.delete();
                }
            }
            String corpus = "samples.pcm";
            try (AssetFileDescriptor asset = assets.openFd(path + corpus)) {
                return Native.open(Native.utf8(root.getPath()), Native.utf8(id),
                        asset.getParcelFileDescriptor().getFd(), asset.getStartOffset(), asset.getLength());
            }
        } catch (IOException error) {
            Log.e("Zarya", "Cannot open voice " + id, error);
            return 0;
        }
    }

    String selected() {
        List<String> voices = installed();
        String id = settings.getString("voice", "");
        return voices.contains(id) ? id : voices.isEmpty() ? null : voices.get(0);
    }
}

