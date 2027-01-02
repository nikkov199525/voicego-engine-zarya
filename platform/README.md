# Zarya for NVDA

This branch contains the NVDA driver and a Windows C bridge linked against the common Zarya Rust engine in the repository root. Merge updates from `main` to update that engine. Both Windows architectures use the same external `sonya` pack (the same format and sample corpus as VoiceGo).

Build on Windows with Python 3.12+, Rust MSVC and the i686/x86_64 MSVC Rust targets:

```powershell
python platform/build.py --pack D:/projects/speech-engines/voices/sonya
python platform/test_nvda.py dist/Zarya-1.2.16.nvda-addon
```

The add-on is written to dist. The test extracts it to a temporary directory, loads the real native DLL and simulates NVDA audio, notifications and cancellation. The driver supports character mode, indexes, breaks, pitch, volume and rate. Adjacent text fragments share one intonation contour. Indexes, breaks, spelling and changes in speech parameters retain their boundaries. The rate control follows the reference scale near normal speech, with 40% corresponding to approximately 1.48x the engine's normal rate.

The voice pack is supplied at build time. The optional `extra_stress.tsv`, `stress.zlex` and `yo.zlex` files next to the audio supplement the built-in dictionary. Keep the pack and generated add-ons outside Git.

