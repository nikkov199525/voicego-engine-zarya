# Changelog

## Unreleased

- Calibrated isolated character names, articulation, pitch and level. The
  optional `character_gain` metadata setting adjusts their playback level.
- Refined English questions, short Russian questions, homograph recognition
  and technical version identifiers, including leading zeroes.
- Windows positional PCM reads and bounded embedded PCM ranges.
- Russian and English mixed-text frontend, numeric and technical normalization,
  character navigation and explicit spelling, expanded pronunciation handling.
- Pitch-preserving tempo scaling, calibrated amplitude and clause/character
  contours, tuned unit durations and smoothed joins and phrase boundaries.
- Bounded streaming, cancellation checks, size-aware C ABI initialization and
  CLI argument/overlay validation.
- DTW-aligned quality metrics with timeline measurements and explicit rejection
  of empty output; deterministic bounded-memory voice pack packaging.

## 0.2.0 (2026-12-27)

- Persona/timbre preset subsystem: 12 canonical built-in presets
  (`neutral`, `warm`, `bright`, `soft`, `young`, `deep`, `radio`, `resonant`,
  `whisper`, `velvet`, `warmbreath`, `softlow`) with aliases, plus optional
  pack-defined personas in `presets.toml` validated on pack open.
- Bounded DSP chain: formant spectral-envelope warp before TD-PSOLA, preset
  `pitch_semitones` in the PSOLA contour, envelope-shaped breath noise, low
  shelf / presence / high shelf biquad EQ, pause scaling and a soft output
  limiter (no hard clips). Neutral rendering bypasses the chain.
- C ABI v1 backward-compatible `zarya_tts_params` extension: `preset`,
  `persona`, `flags` override bits, `pitch_semitones`, `formant_scale`,
  `eq_low_db`, `eq_presence_db`, `eq_high_db`, `breath_db`, `pause_scale`;
  new `zarya_tts_preset_names()`. Legacy 0.1 `struct_size` still accepted.
- CLI: `--preset NAME`, `--persona NAME`, `--list-presets` and explicit style
  flags (`--pitch-semitones`, `--formant`, `--eq-low`, `--eq-presence`,
  `--eq-high`, `--breath-db`, `--pause-scale`).
- Tests: preset parsing/aliases/clamping, pack persona validation, DSP
  bounds/determinism, objective F0/formant/EQ/breath checks, streaming/cancel
  with presets, C ABI smoke with presets and legacy struct compatibility.
