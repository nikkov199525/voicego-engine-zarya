# Voice pack format v1

Zarya loads voice data from an external pack directory; no audio samples,
unit databases, metadata or voice-specific binaries are shipped in this crate.

## Directory layout

```text
pack/
  meta.tsv      # UTF-8 key<TAB>value metadata
  unitdb.dat    # binary unit database (format below)
  samples.pcm   # raw little-endian signed 16-bit mono PCM corpus
  presets.toml  # optional persona overrides/additions (format below)
```

Packs without `presets.toml` use the 12 built-in persona presets unchanged;
the format stays backward compatible.

### `meta.tsv`

Comments start with `#`; lines are `key<TAB>value`:

| Key | Meaning | Default |
|---|---|---|
| `name` | voice name exposed through the engine/CLI | directory name |
| `language` | BCP-47-ish language tag | `ru` |
| `sample_rate` | PCM sample rate in Hz, 8,000–96,000 | `22050` |
| `channels` | PCM channel count (must be `1`) | `1` |
| `sample_format` | PCM encoding (must be `s16le`) | `s16le` |
| `output_gain` | calibrated linear output gain, 0.25–4.0 | `1.0` |
| `character_gain` | additional gain for isolated character names, 0.5–2.0 | `1.0` |
| `version` | pack version string | `0.1.0` |

Example:

```tsv
name	sonya
language	ru
sample_rate	22050
version	0.1.0
```

### `samples.pcm`

Concatenated mono S16LE samples at `sample_rate` (22,050 Hz for the reference
voice). Sample offsets are derived from unit record tick positions:

```text
s0 = round(start_ticks * sample_rate / 10000)
s1 = round((start_ticks + dur_ticks) * sample_rate / 10000)
```

A 0.1 ms tick unit means `start` and `dur` are in 1/10,000 s.

The Rust API also supports PCM stored inside a larger file through
`SynthEngine::open_with_sample_range`. The offset is measured in bytes and
may be odd, while the length is even and must cover every nonempty unit.
Reads are bounded by that range, enabling stored ZIP/APK PCM without extraction.

### `unitdb.dat`

All integers are little-endian. Zarya's compact index begins with the magic
`ZARYAUB1` and five unsigned 32-bit counts (left keys, left candidate ids,
right keys, right candidate ids, records). The payload follows in order:

1. Left keys, one candidate offset for each left key, and left candidate ids.
2. Right keys, one candidate offset for each right key, and right candidate ids.
3. Ten feature bytes per record, padded to a multiple of four bytes.
4. Twenty bytes per record containing the sample start, duration and features.

The loader also accepts existing indexes with the legacy header length,
ordered context keys, offsets, terminal wildcard lists and record count.
The positions and sizes of the individual arrays are determined from the
file. Older padded synthetic indexes remain supported.

`rec10` holds 10 feature bytes per unit record. `rec20` is a 20-byte stride:
`start`/`flag` in the first little-endian `u32` (`start = dword & 0x7fffffff`,
`flag = dword >> 31`), `dur = (byte4 << 4) | (byte5 >> 4)` (12-bit ticks,
0–409.5 ms). In an extended index, bytes 6–17 contain four triples of spectral
codes and bytes 18–19 describe the pitch at each edge. Compact packs can
leave these bytes empty. Record ids outside
`[0, nrec)` are rejected safely as empty records.

Candidate lookup uses a context key over the raw phone bytes
`(left, current, right)`:

```text
code(b) = b - 0x23  if b >= 0x23 and b <= 0x7b, else 88 (wildcard)
key     = 89 * (89 * code(left) + code(current)) + code(right)
```

`code(0) = 88` and `code('#') = 0` select the wildcard/boundary conventions used
by the pack. For a left half, a miss falls back to the right-wildcard key
(`right=88`) and then to the both-wildcard key; for a right half the left is
wildcarded analogously. Keys are sorted ascending; offsets index candidate ids
relative to the table start. A malformed/truncated file or out-of-range
candidate id yields no candidates or an empty record instead of panicking.

### Optional selection tables

The extended index appends two lists per phone code, one per half. The
directory holds 176 start indices (u32), then 176 lengths (u16). Nonempty
lists cover the records in order. Three symmetric 128 × 128 byte matrices
give the cost of changing spectral codes across a cut.

Each phone in the raw alphabet can also have eight context tables. They
describe the preceding, following, second preceding and second following
phone, with left and right halves interleaved. Each table contains the
upper triangle of a symmetric cost matrix (u16), a phone-to-class mapping
(bytes) and row offsets (u16). Each section is aligned to four bytes.
Invalid or missing context tables fall back to direct comparisons.

For connected speech with an extended index the engine scores both halves
of each phone in a bounded search across a phrase. It uses duration, pitch,
stress and neighbour features from `rec10` along with the spectral costs.
For Russian words it also scores the phone's position in the syllable,
the syllable's position in the phrase and the accent of the whole syllable.
A length flag helps select a single sustained fragment for a merged pair of
sounds. A pause and a sentence ending have separate pitch targets.

When an extended index is available the reader estimates typical durations
and their variation from the voice's own recordings, grouped by the phone,
its length mark and its two neighbouring sound classes. Sparse contexts keep
the unmodified duration target. The two pitch labels at a join guide the
search for a matching waveform period. The PCM still determines whether
there is enough periodic energy to crossfade voiced cycles.
Before dropping a candidate, the selector also checks for continuations
of the previous recording. Adjacent units from one uninterrupted recording
share one PCM boundary even if the labels differ by up to three 0.1 ms
ticks. A recording boundary flag always prevents this direct join.
At other joins the renderer estimates the period on both sides. For voiced
audio it extends each edge by less than one cycle from the samples already
read. It searches for matching phases, blends the two cycles with a
raised-cosine window and gradually releases the level correction. Noise and
stop releases use a short crossfade without repeating samples. A streaming
callback receives only samples outside the part still needed for a join.

At neutral pitch the original pitch movement is retained. The isolated
character renderer and packs without valid join tables keep local selection
and explicit pitch contours.

## Optional personas (`presets.toml`)

A pack may override built-in persona presets or add new ones with an optional
`presets.toml` file in the pack directory. Persona tables are named
`[personas.<name>]`; names are lower-cased ASCII letters, digits, `_` or `-`.
Missing keys default to neutral values. The file is plain UTF-8 TOML subset:
comments (`#`), blank lines, `[personas.<name>]` headers and numeric
`key = value` assignments.

```toml
[personas.warm]
pitch_semitones = -1.0
formant_scale = 0.97
eq_low_db = 2.5
eq_presence_db = -1.5
eq_high_db = -2.0
breath_db = -18.0
pause_scale = 1.1

[personas.bright]
pitch_semitones = 1.0
formant_scale = 1.03
eq_low_db = -1.0
eq_presence_db = 1.5
eq_high_db = 2.0
breath_db = -20.0
pause_scale = 0.95
```

Allowed keys and validation ranges (each value must be finite and inside the
range; invalid values fail pack validation when the pack is opened):

| key | range | meaning |
|---|---|---|
| `pitch_semitones` | -5.0 … 7.0 | added to pitch/PSOLA contour |
| `formant_scale` | 0.90 … 1.10 | spectral-envelope frequency warp |
| `eq_low_db` | -3.0 … 3.0 | low shelf ~250 Hz |
| `eq_presence_db` | -2.5 … 2.5 | presence peak ~3 kHz |
| `eq_high_db` | -3.0 … 3.0 | high shelf ~5 kHz |
| `breath_db` | 0 (off) or -30.0 … -12.0 | breath noise dB relative to voiced RMS |
| `pause_scale` | 0.5 … 1.5 | pause-duration multiplier |

Unknown tables/keys, duplicate personas or keys, malformed numbers and
out-of-range values are rejected with the file path and line number. A pack
persona with the same name as a built-in replaces it; new names are appended
to the engine/CLI preset listing (`zarya-tts --list-presets`). Built-in
aliases (`none`, `smooth`, `youthful`, etc.) resolve to the corresponding
canonical built-in unless the pack explicitly defines that exact name. The
default preset remains `neutral`.

## Raw phone alphabet

The 57-symbol alphabet used in unit databases and dictionaries is:

```text
JYIHaAyiuU^$@oOeEPpBbTtDdKkGgFfVvXxCcswzWSqQZhNnRrMmLlj?#
```

- Stressed vowels: `a A o O e E i y u U`.
- Reduced vowels include `^` and `@` after hard consonants, `$` and `I`
  after soft consonants and sibilants, `J` and `Y` for unstressed `у`,
  and `H` for reduced `о` in vowel sequences.
- Hard/soft consonant pairs: `p/P`, `b/B`, `t/T`, `d/D`, `k/K`, `g/G`,
  `f/F`, `v/V`, `s/C`, `z/w`, `x/X`, `m/M`, `n/N`, `l/L`, `r/R`.
- Always hard/soft: `Z` (ж), `S` (ш), `Q` (ч), `W` (щ), `c` (ц), `j` (й).
- `#` marks phrase boundaries; the optional `?` represents a separate vowel onset.

Voice packs are data files supplied by the user; ensure you have the right to
use them. Refer to `docs/PROVENANCE.md`.
