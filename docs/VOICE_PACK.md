# Voice pack format v1

Zarya loads voice data from an external pack directory; no audio samples,
unit databases, metadata or voice-specific binaries are shipped in this crate.

## Directory layout

```text
pack/
  meta.tsv      # UTF-8 key<TAB>value metadata
  unitdb.dat    # binary unit database (format below)
  samples.pcm   # raw little-endian signed 16-bit mono PCM corpus
```

### `meta.tsv`

Comments start with `#`; lines are `key<TAB>value`:

| Key | Meaning | Default |
|---|---|---|
| `name` | voice name exposed through the engine/CLI | directory name |
| `language` | BCP-47-ish language tag | `ru` |
| `sample_rate` | PCM sample rate in Hz, 8,000–96,000 | `22050` |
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

### `unitdb.dat`

All integers are little-endian. A 0x90-byte header is followed by a payload at
offset `0x90`. Fixed tables (left-half context index):

| Field | Offset (from payload) | Entries |
|---|---|---|
| left keys A (`u32`) | `0` | `0x9a7b` |
| left offsets B (`u32`) | `0x269ec` | `0x9a7b` |
| left candidate ids C (`u32`) | `0x4d3d8` | `0xa7d89` |
| right keys D (`u32`) | `0x2ec9fc` | `0x9a85` |
| right offsets E (`u32`) | `0x313410` | `0x9a85` |
| right candidate ids F (`u32`) | `0x339e24` | `0xae8ce` |
| record count `nrec` (`u32`) | `0x5f415c` | 1 |
| `rec10` array | `0x5f4160` | `nrec * 10` bytes |
| `rec20` array | 4-byte aligned after `rec10` | `nrec * 20` bytes |

`rec10` holds 10 feature bytes per unit record. `rec20` is a 20-byte stride:
`start`/`flag` in the first little-endian `u32` (`start = dword & 0x7fffffff`,
`flag = dword >> 31`), `dur = (byte4 << 4) | (byte5 >> 4)` (12-bit ticks,
0–409.5 ms); bytes 6–19 are reserved/padding. Record ids outside
`[0, nrec)` are rejected safely as empty records.

Candidate lookup uses a context key over the raw phone bytes
`(left, current, right)`:

```text
code(b) = b - 0x23  if b >= 0x23 and b <= 0x7b, else 88 (wildcard)
key     = 89 * (89 * code(left) + code(current)) + code(right)
```

`code(0)` and `code('#') = 0x23` select the boundary/wildcard conventions used
by the pack. For a left half, a miss falls back to the right-wildcard key
(`right=88`) and then to the both-wildcard key; for a right half the left is
wildcarded analogously. Keys are sorted ascending; offsets index candidate ids
relative to the table start. A malformed/truncated file or out-of-range
candidate id yields no candidates or an empty record instead of panicking.

Half pairing: left half `L` and right half `R` belong to the same recorded unit
when `rec10` is equal and `R.start == L.start + L.dur` (modulo 32-bit start);
paired halves are concatenated sample-exactly. Unpaired halves are joined by
period-aligned COLA crossfades.

## Raw phone alphabet

The 57-symbol alphabet used in unit databases and dictionaries is:

```text
JYIHaAyiuU^$@oOeEPpBbTtDdKkGgFfVvXxCcswzWSqQZhNnRrMmLlj?#
```

- Stressed vowels: `a A o O e E i y u U`.
- Reduced vowels: `^ @ $ I J Y` (`^`/`@` hard-vowel reduction, `$`/`I`
  soft/sibilant reduction, `J`/`Y` unstressed `у`).
- Hard/soft consonant pairs: `p/P`, `b/B`, `t/T`, `d/D`, `k/K`, `g/G`,
  `f/F`, `v/V`, `s/C`, `z/w`, `x/X`, `m/M`, `n/N`, `l/L`, `r/R`.
- Always hard/soft: `Z` (ж), `S` (ш), `Q` (ч), `W` (щ), `c` (ц), `j` (й).
- `#` marks phrase boundaries; `?` is reserved.

Voice packs are data files supplied by the user; ensure you have the right to
use them. Refer to `docs/PROVENANCE.md`.
