# Zarya for Android

This branch contains a standalone Android TextToSpeech service and JNI bridge linked with the common Rust engine in the repository root. Merge updates from `main` to update that engine. Supply the same external `sonya` voice pack used by VoiceGo and NVDA.

Build on Windows with Python 3.12+, Rust, Android SDK 35, build-tools 36.0.0, NDK 28.2.13676358 and JDK 17+:

```powershell
python platform/build.py --pack D:/projects/speech-engines/voices/sonya
```

The builder creates an APK for arm64-v8a, armeabi-v7a, x86_64 and x86 under dist, and verifies its signature and alignment. The Russian voice also has an English locale alias using the same acoustic inventory. The PCM stream is read directly from the APK with checked byte bounds, while small metadata is cached locally for direct boot.

The optional `extra_stress.tsv`, `stress.zlex` and `yo.zlex` beside `meta.tsv` supply additional Russian word stresses and restore omitted ё. The app refreshes these files when opening the voice and removes stale hints if the new pack omits them.

To produce an upgrade compatible with an existing installed Zarya app, supply its signing key and password file with `--keystore` and `--password-file`. Otherwise the script makes a local key in the ignored build directory. Keep keys, voice data and APK artifacts outside Git.

