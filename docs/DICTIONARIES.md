# Dictionaries

Zarya starts from built-in Russian and English lexicons and overlays external dictionary
files or directories (`--dict PATH` / `SynthParams::dict_path`, C
`zarya_tts_params.dict_path`, or `ZARYA_DICT_DIR`). Overlays replace entries
by key; new words are appended. Built-in files live in `dicts/`:

| File | Purpose | Entries |
|---|---|---:|
| `ru_stress.tsv` | word stress lexicon | 4,039 |
| `ru_stress_overlay.tsv` | common additions/fixes | 1,823 |
| `ru_homographs.tsv` | context-sensitive stress rules | 388 |
| `ru_abbreviations.tsv` | abbreviation expansions | 69 |
| `ru_numbers.tsv` | Russian number forms | 129 |
| `ru_pronunciation.tsv` | whole-word raw-phone exceptions | 62 |
| `en_pronunciation.tsv` | English raw-phone pronunciation exceptions | 893 |
| `en_stress.tsv` | primary accents in English phone sequences | 255 |

## Optional stress hints in a voice pack

Place `extra_stress.tsv` beside the voice's `meta.tsv`. Each UTF-8 data line
contains a Russian word, a tab and a 1-based vowel ordinal. Blank lines and
lines beginning with `#` are ignored. Invalid ordinals and conflicting new
entries fail the load with a line number. No partial changes are applied.

The engine and `--dump-plan --pack PATH` load these hints automatically.
Existing words, abbreviations, homographs and words with ё are protected.
Explicit accents and user dictionaries take precedence. Hints apply only to
the listed forms and do not retrain the suffix model.

### Large word lists

The optional `stress.zlex` in the same directory stores exact forms in a
compact acyclic graph. Each entry is a lowercase Russian word from а to я
without ё, followed by a tab and its 1-based stress ordinal. Prepare a
strictly sorted UTF-8 TSV with unique words in Unicode code point order.
Run the following command with a new output file.

```sh
cargo run --release --example pack_stress -- sorted.tsv stress.zlex
```

An independent optional `yo.zlex` uses the same format. Its value is the
1-based **vowel** ordinal of the е to restore as ё. For example, the entry
for `елочка` uses 1 and the entry for `приемник` uses 2. Omit ambiguous
pairs such as все and всё. The reader only changes an е at that position.

```sh
cargo run --release --example pack_stress -- sorted-yo.tsv yo.zlex
```

Copy the results into the voice directory. Keep source lists and compiled
indexes with your external pack. Dictionary clones share the indexes.
Explicit accents, user entries and contextual readings take precedence.
The pack's text hints override the compact stress index. The engine
validates all supplied files before merging. Missing files leave the
built-in dictionaries and rules available.

The binary format starts with `ZARYAS01` and a little-endian u32 count of
the remaining 32-bit words. Each node starts with a word containing its
1-based ordinal in the low byte (zero for a nonterminal) and the edge count
above it. The next words encode sorted edges, with a five-bit letter number
(а = 0) below a child node's word offset relative to the first node.
Children precede parents and the last node is the root. The file size limit
is 64 MiB.

## Formats

All files are UTF-8, comments start with `#`; empty lines are ignored. A file
can use tab-separated TSV or the legacy line syntax noted below. A file may
also contain section headers to mix kinds in one file:
`[stress]`, `[pronunciation]`, `[homographs]`, `[abbreviations]`, `[numbers]`.
Without headers, filenames `ru_stress*.tsv`, `ru_pronunciation*.tsv`,
`en_pronunciation*.tsv`, `ru_homographs*.tsv`, `ru_abbreviations*.tsv`, `ru_numbers*.tsv` select the
kind; otherwise each line is inferred.

### Stress

```tsv
word<TAB>N
```

`N` is the 1-based vowel ordinal in the lowercase word (1 = first vowel).
Legacy form: `word stress=N` where `N` is 0-based. Examples:

```tsv
мама	1
кино	2
поезд	1
чисто	1
цапля	1
```

Unstressed words not present in the lexicon use: explicit `ё`, single-vowel
words, productive suffix rules (`-ение/-ание/-яние`, `-ировать...`, `-ой`,
final `-о`) and a suffix stress model trained from the stress lexicon.

### Pronunciation

```tsv
word<TAB>p1 p2 ...
```

Each token is one symbol from the raw phone alphabet documented in
`docs/VOICE_PACK.md` (see `dicts/ru_pronunciation.tsv`). Legacy form:
`word = p1 p2 ...`. Use this for lexical exceptions that G2P cannot derive.

English lookup is case-insensitive. Unknown English words use productive
spelling rules and initialisms use names of letters. Pronunciations are mapped
to the shared acoustic inventory. Loading an invalid overlay returns an error
and leaves the previous dictionary unchanged.

### Homographs

```tsv
word<TAB>condition<TAB>N
```

`N` is 1-based. `condition` is `-` (default), `prev=WORD`, `next=WORD`, or
`prev=WORD&next=WORD`. Context stops at a pause. A preceding cardinal
can match its last spoken word, so `prev=три` covers both «три» and «23».
An explicit numeric key takes precedence. Rules are tried in file order.
A matching rule wins over the stress dictionary. An external homograph file
replaces built-in rules for the words it mentions.

### Abbreviations

```tsv
abbreviation<TAB>spoken expansion
```

Matching is case-insensitive on word boundaries; longest match wins. Legacy
form also accepts `abbreviation = expansion`. Example: `т.д.	так далее`.

### Numbers

```tsv
key<TAB>form1|form2|...
```

Cardinals use masculine `form1` and feminine `form2`. The entry for 1
also accepts a neuter `form3` for phrases such as «21 сообщение». Ordinals use
`masc|neut|fem|gen|prep|dat|instr|plural nom|plural gen/prep` in order. The
normalizer expands digits, dates and common units before tokenization; see
`dicts/ru_numbers.tsv` for the full key table.

Legacy forms: `word stress=N`, `word = p1 p2 ...`, `abbr = expansion`,
`key = form1|form2`.

## Loading order

1. Built-in dictionary (`g2p::builtin_dictionary`): stress, stress overlay,
   homographs, abbreviations, numbers, then embedded common-word stress fixes.
2. `ZARYA_DICT_DIR` (if set at `SynthEngine::open`).
3. Per-call `dict_path`: a file (kind from name or headers) or directory loaded
   in sorted filename order; the suffix stress model is rebuilt after loading.

Loading returns an error string with file/line on malformed input, unknown raw
phone symbols, bad stress ordinals, unknown section names or unreadable paths.
Errors during synthesis map to `SynthError::Synth` / `ZARYA_TTS_ERR_SYNTH`.
