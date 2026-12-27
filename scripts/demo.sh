#!/usr/bin/env bash
# Render demo phrases with zarya-tts. Usage: scripts/demo.sh OUT_DIR [PACK_DIR]
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="${1:-demo-out}"
PACK="${2:-${ZARYA_TEST_PACK:-voices/sonya}}"
mkdir -p "$OUT"
BIN="${CARGO_TARGET_DIR:-target}/release/zarya-tts"
if [ ! -x "$BIN" ]; then
  cargo build --release --bin zarya-tts
fi
render() {
  local name="$1" text="$2"; shift 2
  "$BIN" --pack "$PACK" --text "$text" --out "$OUT/$name.wav" "$@" 2>"$OUT/$name.log"
}
render sonya_privet "Привет!"
render sonya_mama "Мама мыла раму."
render sonya_question "Как дела?"
render sonya_numbers "Один два три. Сто двадцать три. Сорок пять рублей."
render sonya_long "Сегодня хорошая погода, и мы пойдём гулять в парк после работы. Пожалуйста, повторите ещё раз."
render sonya_stream "Москва — столица России." --stream --chunk 256
render sonya_warm "Привет!" --preset warm
render sonya_bright "Привет!" --preset bright
render sonya_whisper "Привет!" --preset whisper
render sonya_softlow "Привет!" --preset softlow
ls -l "$OUT"/*.wav
