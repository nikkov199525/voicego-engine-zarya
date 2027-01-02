//! Zarya Russian frontend: text normalization, number expansion, stress
//! assignment and rule-based grapheme-to-phoneme conversion to the 57-symbol
//! internal raw phone alphabet used by Zarya voice packs.
//!
//! The rules are our own formulation of standard Russian orthoepy:
//!  - palatalization before е, ё, и, ю, я, ь;
//!  - iotation at word start, after signs and in accented vowel sequences;
//!  - stress-dependent vowel reduction, including a distinct weak vowel
//!    after soft consonants and contraction of weak vowel sequences;
//!  - regressive voicing assimilation for obstruents and final devoicing;
//!  - lexical exceptions (что, конечно, сегодня, -ого/-его, etc.);
//!  - stress from an embedded dictionary + small rule set (ё, single vowel),
//!    extensible with a user dictionary file at runtime.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct TargetPhone {
    pub sym: String,
    /// True if a word boundary follows this phone (used as selection context).
    pub words_after: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetItem {
    Phone(TargetPhone),
    PauseMs(u32),
}

#[derive(Clone, Debug, Default)]
pub struct Segment {
    pub items: Vec<TargetItem>,
    /// Trailing pause after this segment (sentence end).
    pub trailing_pause_ms: u32,
    /// Sentence-final `?` (rising question intonation).
    pub question: bool,
    /// Sentence-final `!` (emphatic exclamation contour).
    pub exclaim: bool,
}

pub(crate) struct PlannedSegment {
    pub segment: Segment,
    pub falling_question: bool,
    pub features: Vec<PhoneFeatures>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct PhoneFeatures {
    pub english: bool,
    pub initialism: bool,
    pub proclitic: bool,
    pub attach_to_next: bool,
    pub final_i: bool,
    pub question_onset: bool,
    pub fixed: bool,
    pub lengthened: bool,
    pub stressed: bool,
    pub spelled: Option<char>,
}

#[derive(Clone, Debug, Default)]
pub struct DictEntry {
    pub stress: Option<usize>,
    pub phones: Option<Vec<String>>,
}

/// A context-sensitive stress rule for a homograph word. `prev`/`next` are
/// lowercase adjacent word tokens; `None` means "any" (the `-` default rule).
#[derive(Clone, Debug, PartialEq)]
pub struct HomographRule {
    pub word: String,
    pub prev: Option<String>,
    pub next: Option<String>,
    pub stress: usize, // 0-based vowel ordinal
}

/// Counts of loaded lexical entries (useful for diagnostics/tests).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DictionaryStats {
    pub words: usize,
    pub stress: usize,
    pub pronunciations: usize,
    pub homographs: usize,
    pub abbreviations: usize,
    pub numbers: usize,
}

/// Internal raw phone alphabet for Zarya voice packs.
pub const RAW_PHONE_ALPHABET: &str = "JYIHaAyiuU^$@oOeEPpBbTtDdKkGgFfVvXxCcswzWSqQZhNnRrMmLlj?#";

fn is_known_phone(token: &str) -> bool {
    token.chars().count() == 1
        && token
            .chars()
            .next()
            .map_or(false, |c| RAW_PHONE_ALPHABET.contains(c))
}

#[derive(Clone, Debug, Default)]
pub struct Dictionary {
    words: HashMap<String, DictEntry>,
    // Voice-specific stress is only a fallback. It must not change the
    // suffix model or the priority of explicit and contextual readings.
    pack_stress: std::sync::Arc<HashMap<String, u8>>,
    form_index: Option<std::sync::Arc<crate::stress_index::Index>>,
    yo_index: Option<std::sync::Arc<crate::stress_index::Index>>,
    // The value identifies the omitted ё by its vowel ordinal. User
    // dictionary entries and manually accented tokens keep their spelling.
    builtin_yo: HashMap<String, usize>,
    homographs: HashMap<String, Vec<HomographRule>>,
    abbreviations: HashMap<String, String>,
    numbers: HashMap<String, Vec<String>>,
    /// Suffix -> counts of stress distance from word end (1..=5 vowels).
    suffix_stress: HashMap<String, [u32; 6]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DictKind {
    Stress,
    Pronunciation,
    Homograph,
    Abbreviation,
    Number,
    Auto,
}

fn dict_kind_from_name(name: &str) -> DictKind {
    let n = name.to_ascii_lowercase();
    if n.contains("stress") {
        DictKind::Stress
    } else if n.contains("pron") {
        DictKind::Pronunciation
    } else if n.contains("homograph") {
        DictKind::Homograph
    } else if n.contains("abbrev") {
        DictKind::Abbreviation
    } else if n.contains("number") {
        DictKind::Number
    } else {
        DictKind::Auto
    }
}

fn dict_kind_priority(kind: DictKind) -> u8 {
    match kind {
        DictKind::Stress => 0,
        DictKind::Pronunciation => 1,
        DictKind::Homograph => 2,
        DictKind::Abbreviation => 3,
        DictKind::Number => 4,
        DictKind::Auto => 5,
    }
}

fn parse_homograph_condition(cond: &str) -> Result<(Option<String>, Option<String>), String> {
    let c = cond.trim().to_lowercase();
    if c == "-" || c.is_empty() {
        return Ok((None, None));
    }
    let mut prev = None;
    let mut next = None;
    for part in c.split('&') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("prev=") {
            if v.is_empty() {
                return Err("empty prev= word".to_string());
            }
            prev = Some(v.to_string());
        } else if let Some(v) = part.strip_prefix("next=") {
            if v.is_empty() {
                return Err("empty next= word".to_string());
            }
            next = Some(v.to_string());
        } else {
            return Err(format!(
                "bad homograph condition `{cond}` (expected -, prev=X, next=X or prev=X&next=Y)"
            ));
        }
    }
    if prev.is_none() && next.is_none() {
        return Err(format!("bad homograph condition `{cond}`"));
    }
    Ok((prev, next))
}

impl Dictionary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_stress(&mut self, word: &str, stress: usize) {
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return;
        }
        self.builtin_yo.remove(&word);
        self.words.entry(word).or_default().stress = Some(stress);
    }

    pub fn insert_phones(&mut self, word: &str, phones: &[&str]) {
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return;
        }
        let e = self.words.entry(word).or_default();
        e.phones = Some(phones.iter().map(|s| (*s).to_string()).collect());
    }

    pub fn insert_homograph_rule(
        &mut self,
        word: &str,
        condition: &str,
        stress: usize,
    ) -> Result<(), String> {
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return Err("empty homograph word".to_string());
        }
        let (prev, next) = parse_homograph_condition(condition)?;
        self.homographs
            .entry(word.clone())
            .or_default()
            .push(HomographRule {
                word,
                prev,
                next,
                stress,
            });
        Ok(())
    }

    pub fn insert_abbreviation(&mut self, abbr: &str, expansion: &str) {
        let key = abbr.trim().to_lowercase();
        let val = expansion.trim().to_lowercase();
        if !key.is_empty() && !val.is_empty() {
            self.abbreviations.insert(key, val);
        }
    }

    pub fn insert_number_forms(&mut self, key: &str, forms: &[String]) {
        let key = key.trim().to_lowercase();
        let clean: Vec<String> = forms
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !key.is_empty() && !clean.is_empty() {
            self.numbers.insert(key, clean);
        }
    }

    fn indexed_forms(&self) -> usize {
        let Some(index) = self.form_index.as_ref() else {
            return 0;
        };
        let protected: HashSet<_> = self
            .words
            .keys()
            .chain(self.homographs.keys())
            .chain(self.abbreviations.keys())
            .chain(self.pack_stress.keys())
            .collect();
        index.len - protected.iter().filter(|w| index.get(w).is_some()).count()
    }

    pub fn stats(&self) -> DictionaryStats {
        let additional = self
            .pack_stress
            .keys()
            .filter(|w| !self.words.contains_key(*w))
            .count()
            + self.indexed_forms();
        DictionaryStats {
            words: self.words.len() + additional,
            stress: self.words.values().filter(|e| e.stress.is_some()).count() + additional,
            pronunciations: self.words.values().filter(|e| e.phones.is_some()).count(),
            homographs: self.homographs.values().map(|v| v.len()).sum(),
            abbreviations: self.abbreviations.len(),
            numbers: self.numbers.len(),
        }
    }

    fn infer_line_kind(line: &str) -> Result<DictKind, String> {
        if line.contains('\t') {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            match cols.len() {
                2 => {
                    if cols[1].parse::<usize>().is_ok() {
                        Ok(DictKind::Stress)
                    } else if cols[1].contains('|') {
                        Ok(DictKind::Number)
                    } else {
                        let toks: Vec<&str> = cols[1].split_whitespace().collect();
                        if !toks.is_empty() && toks.iter().all(|t| is_known_phone(t)) {
                            Ok(DictKind::Pronunciation)
                        } else {
                            Ok(DictKind::Abbreviation)
                        }
                    }
                }
                3 => Ok(DictKind::Homograph),
                _ => Err("expected 2 or 3 tab-separated fields".to_string()),
            }
        } else {
            let mut it = line.splitn(2, char::is_whitespace);
            let _word = it.next().unwrap_or("");
            let rest = it.next().unwrap_or("").trim();
            if rest.starts_with("stress=") {
                Ok(DictKind::Stress)
            } else if rest.starts_with('=') {
                let toks: Vec<&str> = rest[1..].split_whitespace().collect();
                if !toks.is_empty() && toks.iter().all(|t| is_known_phone(t)) {
                    Ok(DictKind::Pronunciation)
                } else {
                    Ok(DictKind::Abbreviation)
                }
            } else {
                Err("expected tab-separated TSV or `word stress=N` / `word = phones`".to_string())
            }
        }
    }

    fn parse_stress_line(&mut self, line: &str, source: &str, ln: usize) -> Result<(), String> {
        if line.contains('\t') {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            if cols.len() < 2 || cols[0].is_empty() {
                return Err(format!("{source}:{ln}: expected `word<TAB>N` (N 1-based)"));
            }
            let n: usize = cols[1]
                .parse()
                .map_err(|_| format!("{source}:{ln}: bad 1-based stress value `{}`", cols[1]))?;
            if n == 0 {
                return Err(format!("{source}:{ln}: stress ordinal must be >= 1"));
            }
            self.insert_stress(cols[0], n - 1);
        } else {
            let mut it = line.splitn(2, char::is_whitespace);
            let word = it.next().unwrap_or("");
            let rest = it.next().unwrap_or("").trim();
            let Some(v) = rest.strip_prefix("stress=") else {
                return Err(format!(
                    "{source}:{ln}: expected `word<TAB>N` or `word stress=N`"
                ));
            };
            let s: usize = v
                .trim()
                .parse()
                .map_err(|_| format!("{source}:{ln}: bad stress value `{v}`"))?;
            self.insert_stress(word, s);
        }
        Ok(())
    }

    fn parse_pronunciation_line(
        &mut self,
        line: &str,
        source: &str,
        ln: usize,
    ) -> Result<(), String> {
        let (word, seq) = if line.contains('\t') {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            if cols.len() < 2 || cols[0].is_empty() {
                return Err(format!("{source}:{ln}: expected `word<TAB>p1 p2 ...`"));
            }
            (cols[0], cols[1])
        } else {
            let mut it = line.splitn(2, char::is_whitespace);
            let word = it.next().unwrap_or("");
            let rest = it.next().unwrap_or("").trim();
            let Some(v) = rest.strip_prefix('=') else {
                return Err(format!(
                    "{source}:{ln}: expected `word<TAB>p1 p2 ...` or `word = p1 p2 ...`"
                ));
            };
            (word, v.trim())
        };
        let tokens: Vec<&str> = seq.split_whitespace().collect();
        if word.is_empty() || tokens.is_empty() {
            return Err(format!("{source}:{ln}: empty pronunciation entry"));
        }
        if let Some(bad) = tokens.iter().find(|t| !is_known_phone(t)) {
            return Err(format!(
                "{source}:{ln}: unknown raw phone symbol `{bad}` (see docs/VOICE_PACK.md for the 57-symbol alphabet)"
            ));
        }
        self.insert_phones(word, &tokens);
        Ok(())
    }

    fn parse_homograph_line(
        &mut self,
        line: &str,
        source: &str,
        ln: usize,
        seen_words: &mut HashSet<String>,
    ) -> Result<(), String> {
        let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
        if cols.len() != 3 || cols[0].is_empty() {
            return Err(format!(
                "{source}:{ln}: expected `word<TAB>condition<TAB>N`"
            ));
        }
        let word = cols[0].to_lowercase();
        let (prev, next) =
            parse_homograph_condition(cols[1]).map_err(|e| format!("{source}:{ln}: {e}"))?;
        let n: usize = cols[2]
            .parse()
            .map_err(|_| format!("{source}:{ln}: bad 1-based stress value `{}`", cols[2]))?;
        if n == 0 {
            return Err(format!("{source}:{ln}: stress ordinal must be >= 1"));
        }
        if seen_words.insert(word.clone()) {
            // An external homograph file replaces built-in rules for words it
            // mentions (while keeping rules for other words).
            self.homographs.remove(&word);
        }
        self.homographs
            .entry(word.clone())
            .or_default()
            .push(HomographRule {
                word,
                prev,
                next,
                stress: n - 1,
            });
        Ok(())
    }

    fn parse_abbreviation_line(
        &mut self,
        line: &str,
        source: &str,
        ln: usize,
    ) -> Result<(), String> {
        let (abbr, expansion) = if line.contains('\t') {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            if cols.len() < 2 || cols[0].is_empty() || cols[1].is_empty() {
                return Err(format!(
                    "{source}:{ln}: expected `abbreviation<TAB>expansion`"
                ));
            }
            (cols[0], cols[1])
        } else {
            let Some((a, b)) = line.split_once('=') else {
                return Err(format!(
                    "{source}:{ln}: expected `abbreviation<TAB>expansion`"
                ));
            };
            (a.trim(), b.trim())
        };
        if abbr.is_empty() || expansion.is_empty() {
            return Err(format!("{source}:{ln}: empty abbreviation entry"));
        }
        self.insert_abbreviation(abbr, expansion);
        Ok(())
    }

    fn parse_number_line(&mut self, line: &str, source: &str, ln: usize) -> Result<(), String> {
        let (key, forms) = if line.contains('\t') {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            if cols.len() < 2 || cols[0].is_empty() || cols[1].is_empty() {
                return Err(format!("{source}:{ln}: expected `key<TAB>form1|form2|...`"));
            }
            (cols[0], cols[1])
        } else {
            let Some((a, b)) = line.split_once('=') else {
                return Err(format!("{source}:{ln}: expected `key<TAB>form1|form2|...`"));
            };
            (a.trim(), b.trim())
        };
        let list: Vec<String> = forms
            .split('|')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if key.is_empty() || list.is_empty() {
            return Err(format!("{source}:{ln}: empty number entry"));
        }
        self.insert_number_forms(key, &list);
        Ok(())
    }

    fn load_typed_text(
        &mut self,
        initial: DictKind,
        text: &str,
        source: &str,
    ) -> Result<usize, String> {
        let mut kind = initial;
        let mut count = 0usize;
        let mut seen_homographs: HashSet<String> = HashSet::new();
        for (idx, raw) in text.lines().enumerate() {
            let ln = idx + 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let section = line[1..line.len() - 1].trim().to_lowercase();
                kind = match section.as_str() {
                    "stress" | "stress.tsv" => DictKind::Stress,
                    "pronunciation" | "pron" | "phones" => DictKind::Pronunciation,
                    "homographs" | "homograph" => DictKind::Homograph,
                    "abbreviations" | "abbreviation" | "abbrev" => DictKind::Abbreviation,
                    "numbers" | "number" => DictKind::Number,
                    other => return Err(format!("{source}:{ln}: unknown section `[{other}]`")),
                };
                continue;
            }
            let line_kind = if kind == DictKind::Auto {
                Self::infer_line_kind(line).map_err(|e| format!("{source}:{ln}: {e}"))?
            } else {
                kind
            };
            match line_kind {
                DictKind::Stress => self.parse_stress_line(line, source, ln)?,
                DictKind::Pronunciation => self.parse_pronunciation_line(line, source, ln)?,
                DictKind::Homograph => {
                    self.parse_homograph_line(line, source, ln, &mut seen_homographs)?
                }
                DictKind::Abbreviation => self.parse_abbreviation_line(line, source, ln)?,
                DictKind::Number => self.parse_number_line(line, source, ln)?,
                DictKind::Auto => unreachable!(),
            }
            count += 1;
        }
        Ok(count)
    }

    /// Load a user dictionary from memory. Supports both the legacy line format
    /// (`word stress=N` with 0-based N; `word = p1 p2 ...`) and the TSV formats
    /// documented in README.md, optionally with `[stress]`, `[pronunciation]`,
    /// `[homographs]`, `[abbreviations]`, `[numbers]` section headers.
    /// Rebuild the suffix stress model from the current stress lexicon.
    pub fn rebuild_stress_model(&mut self) {
        self.suffix_stress.clear();
        for (w, e) in &self.words {
            let Some(st) = e.stress else {
                continue;
            };
            let nv = w.chars().filter(|&c| is_vowel_char(c)).count();
            if nv == 0 || st >= nv {
                continue;
            }
            let from_end = nv - st; // 1 = last vowel stressed
            if from_end > 5 {
                continue;
            }
            let chars: Vec<char> = w.chars().collect();
            for len in 1..=5.min(chars.len()) {
                let suf: String = chars[chars.len() - len..].iter().collect();
                let ent = self.suffix_stress.entry(suf).or_insert([0; 6]);
                ent[from_end] += 1;
            }
        }
    }

    pub fn load_str(&mut self, text: &str) -> Result<usize, String> {
        let mut staged = self.clone();
        let count = staged.load_typed_text(DictKind::Auto, text, "<dictionary>")?;
        staged.rebuild_stress_model();
        *self = staged;
        Ok(count)
    }

    /// Add optional stress hints from the external voice directory. The
    /// file is independent of the built-in and user dictionaries. Parse it
    /// completely before committing any changes.
    pub fn merge_pack_stress(&mut self, pack: &std::path::Path) -> Result<usize, String> {
        let forms = if self.form_index.is_none() {
            crate::stress_index::Index::load(pack)?
        } else {
            None
        };
        let yo = if self.yo_index.is_none() {
            crate::stress_index::Index::load_file(&pack.join("yo.zlex"))?
        } else {
            None
        };
        let path = pack.join("extra_stress.tsv");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut extra = HashMap::with_capacity(text.lines().count());
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let invalid = || {
                format!(
                    "{}:{}: expected a Russian word and a valid stress ordinal",
                    path.display(),
                    i + 1
                )
            };
            let (word, n) = line.split_once('\t').ok_or_else(invalid)?;
            let word = word.to_lowercase();
            let ordinal = n
                .parse::<u8>()
                .ok()
                .and_then(|v| v.checked_sub(1))
                .ok_or_else(invalid)?;
            if !word.chars().all(is_cyrillic_letter)
                || ordinal as usize >= word.chars().filter(|&c| is_vowel_char(c)).count()
            {
                return Err(invalid());
            }
            if self.words.contains_key(&word)
                || self.homographs.contains_key(&word)
                || self.abbreviations.contains_key(&word)
                || self.pack_stress.contains_key(&word)
                || word.contains('ё')
            {
                continue;
            }
            if extra
                .insert(word, ordinal)
                .is_some_and(|prev| prev != ordinal)
            {
                return Err(format!(
                    "{}:{}: conflicting stress entries",
                    path.display(),
                    i + 1
                ));
            }
        }
        let mut added = extra.len();
        if let Some(index) = &self.form_index {
            added -= extra.keys().filter(|w| index.get(w).is_some()).count();
        }
        if self.pack_stress.is_empty() {
            self.pack_stress = std::sync::Arc::new(extra);
        } else {
            std::sync::Arc::make_mut(&mut self.pack_stress).extend(extra);
        }
        if let Some(index) = forms {
            self.form_index = Some(std::sync::Arc::new(index));
            added += self.indexed_forms();
        }
        if let Some(index) = yo {
            self.yo_index = Some(std::sync::Arc::new(index));
        }
        Ok(added)
    }

    fn restore_yo(&self, word: &mut String) {
        if !word.contains('е')
            || word.contains('ё')
            || self.homographs.contains_key(word)
            || self.abbreviations.contains_key(word)
        {
            return;
        }
        let ordinal = self.builtin_yo.get(word).copied().or_else(|| {
            if self.words.contains_key(word) || self.pack_stress.contains_key(word) {
                return None;
            }
            self.yo_index.as_ref()?.get(word)
        });
        if let Some(ordinal) = ordinal {
            if let Some((at, 'е')) = word
                .char_indices()
                .filter(|&(_, c)| is_vowel_char(c))
                .nth(ordinal)
            {
                word.replace_range(at..at + 'е'.len_utf8(), "ё");
            }
        }
    }

    /// Load a dictionary file or a directory of overlay files (`ru_stress.tsv`,
    /// `ru_pronunciation.tsv`, `ru_homographs.tsv`, `ru_abbreviations.tsv`,
    /// `ru_numbers.tsv`). Missing files are skipped; entries overlay the
    /// current dictionary by key (homograph rules replace per word).
    pub fn load_file(&mut self, path: &std::path::Path) -> Result<usize, String> {
        if path.is_dir() {
            return self.load_dir(path);
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let kind = dict_kind_from_name(name);
        let source = path.display().to_string();
        let mut staged = self.clone();
        let n = staged.load_typed_text(kind, &text, &source)?;
        staged.rebuild_stress_model();
        *self = staged;
        Ok(n)
    }

    pub fn load_dir(&mut self, dir: &std::path::Path) -> Result<usize, String> {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut files: Vec<(u8, String, std::path::PathBuf)> = Vec::new();
        for entry in rd {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(ext.as_str(), "tsv" | "txt" | "dict") {
                continue;
            }
            let kind = dict_kind_from_name(name);
            files.push((dict_kind_priority(kind), name.to_lowercase(), path));
        }
        files.sort();
        let mut total = 0usize;
        let mut staged = self.clone();
        for (_, _, path) in files {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let kind = dict_kind_from_name(name);
            let source = path.display().to_string();
            total += staged.load_typed_text(kind, &text, &source)?;
        }
        staged.rebuild_stress_model();
        *self = staged;
        Ok(total)
    }
}

// ---------------------------------------------------------------------------
// Phoneme matching classes
// ---------------------------------------------------------------------------

pub const NO_CLASS: u8 = 255;

/// Map a phoneme symbol to a coarse matching class used for unit lookup.
pub fn symbol_class(sym: &str) -> u8 {
    match sym {
        "p" => 0,
        "b" => 1,
        "t" => 2,
        "d" => 3,
        "k" => 4,
        "g" => 5,
        "f" => 6,
        "v" => 7,
        "s" => 8,
        "z" => 9,
        "m" => 10,
        "n" => 11,
        "r" => 12,
        "x" => 13,
        "Lh" => 14,
        "GL" => 15,
        "GN" => 16,
        "jt" => 17,
        "jd" => 18,
        "jk" => 19,
        "jg" => 20,
        "jp" => 21,
        "jb" => 22,
        "jf" => 23,
        "jv" => 24,
        "js" => 25,
        "jz" => 26,
        "jm" => 27,
        "jr" => 28,
        "jx" => 29,
        "Zg" => 30,
        "$" => 31,
        "Ts" => 32,
        "jT$" => 33,
        "j$" => 34,
        "j" => 35,
        // Stressed vowels
        "`a" => 40,
        "`o" => 41,
        "`e" => 42,
        "`E" => 43,
        "`i" => 44,
        "`Ii" => 45,
        "`u" => 46,
        // Unstressed vowels
        "Ah" | "HEh" | "o" => 50,
        "i" | "I" => 51,
        "Ii" => 52,
        "u" => 53,
        "E" => 54,
        _ => NO_CLASS,
    }
}

/// Stress/quality compatibility cost between a target symbol and a corpus
/// symbol. Returns None when substitution is phonologically disallowed.
pub fn symbol_match_cost(target: &str, corpus: &str) -> Option<f32> {
    if target == corpus {
        return Some(0.0);
    }
    let ct = symbol_class(target);
    let cc = symbol_class(corpus);
    if ct == NO_CLASS || cc == NO_CLASS {
        return None;
    }
    // Consonants must match their class exactly (softness is distinctive).
    if ct < 40 || cc < 40 {
        if ct == cc {
            return Some(0.0);
        }
        return None;
    }
    let tv = vowel_base(target)?;
    let cv = vowel_base(corpus)?;
    let ts = target.starts_with('`');
    let cs = corpus.starts_with('`');
    // Reduced a/o variants are interchangeable.
    if tv == 'r' && cv == 'r' {
        return Some(if ts == cs { 0.12 } else { 0.3 });
    }
    if tv == cv {
        if ts == cs {
            return Some(0.25);
        }
        return Some(1.6); // stress mismatch, same vowel quality
    }
    // ы and и are sometimes close in reduction; allow with penalty.
    if (tv == 'y' && cv == 'i') || (tv == 'i' && cv == 'y') {
        return Some(1.9);
    }
    None
}

fn vowel_base(sym: &str) -> Option<char> {
    let s = sym.strip_prefix('`').unwrap_or(sym);
    Some(match s {
        "a" => 'a',
        "o" => 'o',
        "e" | "E" => 'e',
        "i" | "I" => 'i',
        "Ii" => 'y',
        "u" => 'u',
        "Ah" | "HEh" => 'r',
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Built-in dictionary
// ---------------------------------------------------------------------------

pub fn builtin_dictionary() -> Dictionary {
    let mut d = Dictionary::new();
    // Built-in Russian lexicon (TSV formats documented in README.md).
    // External dictionaries overlay these entries at load time.
    d.load_typed_text(
        DictKind::Stress,
        include_str!("../dicts/ru_stress.tsv"),
        "builtin:ru_stress.tsv",
    )
    .expect("builtin stress dictionary");
    d.load_typed_text(
        DictKind::Stress,
        include_str!("../dicts/en_stress.tsv"),
        "builtin:en_stress.tsv",
    )
    .expect("builtin English stress dictionary");
    d.load_typed_text(
        DictKind::Homograph,
        include_str!("../dicts/ru_homographs.tsv"),
        "builtin:ru_homographs.tsv",
    )
    .expect("builtin homograph dictionary");
    d.load_typed_text(
        DictKind::Abbreviation,
        include_str!("../dicts/ru_abbreviations.tsv"),
        "builtin:ru_abbreviations.tsv",
    )
    .expect("builtin abbreviation dictionary");
    d.load_typed_text(
        DictKind::Number,
        include_str!("../dicts/ru_numbers.tsv"),
        "builtin:ru_numbers.tsv",
    )
    .expect("builtin number dictionary");
    for (name, data) in [
        (
            "ru_pronunciation.tsv",
            include_str!("../dicts/ru_pronunciation.tsv"),
        ),
        (
            "en_pronunciation.tsv",
            include_str!("../dicts/en_pronunciation.tsv"),
        ),
    ] {
        d.load_typed_text(DictKind::Pronunciation, data, name)
            .expect("builtin pronunciation dictionary");
    }
    let stress: &[(&str, usize)] = &[
        // Reference phrases and common words (stress = 0-based vowel ordinal).
        ("привет", 1),
        ("это", 0),
        ("проверка", 1),
        ("русского", 0),
        ("голоса", 0),
        ("ольга", 0),
        ("один", 1),
        ("два", 0),
        ("три", 0),
        ("меня", 1),
        ("кошки", 0),
        ("кошка", 0),
        ("собака", 1),
        ("собаки", 1),
        ("сегодня", 1),
        ("большое", 1),
        ("скорой", 0),
        ("гулять", 1),
        ("встречи", 0),
        ("весь", 0),
        ("день", 0),
        ("будет", 0),
        ("солнечно", 0),
        ("концерт", 1),
        ("состоится", 2),
        ("марта", 0),
        ("года", 0),
        ("году", 1),
        ("год", 0),
        ("дмитрий", 0),
        ("проверка", 1),
        // Gilded phrase vocabulary.
        ("пошли", 1),
        ("пойдём", 1),
        ("понимаете", 2),
        ("понимаешь", 2),
        ("понимаю", 2),
        ("понимает", 2),
        ("понимать", 2),
        ("повторить", 2),
        ("повтори", 2),
        ("повторите", 2),
        ("говорите", 2),
        ("говорю", 2),
        ("говорит", 2),
        ("говорят", 2),
        ("хорошо", 2),
        ("хороший", 1),
        ("хорошего", 1),
        ("пожалуйста", 1),
        ("спасибо", 1),
        ("извините", 2),
        ("извини", 2),
        ("извинений", 2),
        ("здравствуйте", 0),
        ("свидания", 1),
        ("пока", 1),
        ("дела", 1),
        ("как", 0),
        ("что", 0),
        ("чтобы", 0),
        ("сколько", 0),
        ("тебе", 1),
        ("лет", 0),
        ("ещё", 1),
        ("раз", 0),
        ("сейчас", 1),
        ("зарегистрированный", 3),
        ("зарегистрированы", 3),
        ("пользователь", 0),
        ("правильно", 0),
        ("говорю", 2),
        ("поняла", 2),
        ("понял", 0),
        ("большая", 1),
        ("честь", 0),
        ("добрый", 0),
        ("уважаемый", 2),
        ("господин", 2),
        ("прошу", 1),
        ("прости", 1),
        ("простите", 1),
        ("красотка", 1),
        ("любимый", 1),
        ("любимая", 1),
        ("горячий", 1),
        ("всем", 0),
        ("делаешь", 0),
        ("значит", 0),
        ("тобой", 1),
        ("происходит", 2),
        ("сказать", 1),
        ("сказал", 1),
        ("сказали", 1),
        ("хочешь", 0),
        ("этим", 0),
        ("вами", 0),
        ("конечно", 1),
        ("ничего", 2),
        ("нет", 0),
        ("да", 0),
        ("не", 0),
        ("вы", 0),
        ("ты", 0),
        ("я", 0),
        ("она", 1),
        ("он", 0),
        ("оно", 1),
        ("мы", 0),
        ("они", 1),
        ("мама", 0),
        ("папа", 0),
        ("приветствую", 1),
        ("до", 0),
        ("свидания", 1),
        ("извиниться", 2),
        ("пожалуй", 1),
        ("можно", 0),
        ("нужно", 0),
        ("надо", 0),
        ("трудно", 0),
        ("легко", 1),
        ("очень", 0),
        ("время", 0),
        ("времени", 0),
        ("час", 0),
        ("минута", 1),
        ("минуты", 1),
        ("секунда", 1),
        ("утро", 0),
        ("вечер", 0),
        ("ночь", 0),
        ("доброе", 0),
        ("пожаловать", 1),
        ("рад", 0),
        ("рада", 0),
        ("готов", 1),
        ("готова", 1),
        ("готовы", 1),
        ("слушаю", 0),
        ("слушайте", 0),
        ("внимание", 1),
        ("пожалуйста", 1),
        ("скажите", 1),
        ("подскажите", 2),
        ("помогите", 2),
        ("помочь", 1),
        ("помощь", 0),
        ("знаю", 0),
        ("думаю", 0),
        ("вижу", 0),
        ("слышу", 0),
        ("хочу", 1),
        ("можете", 0),
        ("можешь", 0),
        ("будьте", 0),
        ("добры", 1),
        ("сегодня", 1),
        ("большое", 1),
        ("скорой", 0),
        ("гулять", 1),
        ("встречи", 0),
        ("завтра", 0),
        ("вчера", 1),
        ("сейчас", 1),
        ("потом", 1),
        ("здесь", 0),
        ("там", 0),
        ("тут", 0),
        ("где", 0),
        ("куда", 1),
        ("откуда", 1),
        ("почему", 2),
        ("потому", 2),
        ("когда", 1),
        ("который", 1),
        ("которая", 1),
        ("которые", 1),
        ("русский", 0),
        ("русская", 0),
        ("голос", 0),
        ("голосом", 0),
        ("говорит", 2),
        ("звучит", 1),
        ("число", 1),
        ("числа", 1),
        ("номер", 0),
        ("проверьте", 1),
        ("работает", 1),
        ("работать", 1),
        ("работа", 1),
        ("система", 1),
        ("программа", 1),
        ("компьютер", 1),
        ("телефон", 2),
        ("сообщение", 2),
        ("новость", 0),
        ("новости", 0),
        ("погода", 1),
        // Numbers.
        ("ноль", 0),
        ("четыре", 1),
        ("пять", 0),
        ("шесть", 0),
        ("семь", 0),
        ("восемь", 0),
        ("девять", 0),
        ("десять", 0),
        ("одиннадцать", 1),
        ("двенадцать", 1),
        ("тринадцать", 1),
        ("четырнадцать", 1),
        ("пятнадцать", 1),
        ("шестнадцать", 1),
        ("семнадцать", 1),
        ("восемнадцать", 2),
        ("девятнадцать", 2),
        ("двадцать", 0),
        ("тридцать", 0),
        ("сорок", 0),
        ("пятьдесят", 2),
        ("шестьдесят", 2),
        ("семьдесят", 0),
        ("восемьдесят", 0),
        ("девяносто", 2),
        ("сто", 0),
        ("двести", 0),
        ("триста", 0),
        ("четыреста", 1),
        ("пятьсот", 1),
        ("шестьсот", 1),
        ("семьсот", 1),
        ("восемьсот", 2),
        ("девятьсот", 2),
        ("тысяча", 0),
        ("тысячи", 0),
        ("тысяч", 0),
        ("миллион", 2),
        ("миллиона", 2),
        ("миллионов", 2),
        ("миллиард", 2),
        ("первый", 0),
        ("первого", 0),
        ("второй", 1),
        ("второго", 1),
        ("третий", 0),
        ("третьего", 0),
        ("четвёртый", 1),
        ("четвёртого", 1),
        ("пятый", 0),
        ("пятого", 0),
        ("шестой", 1),
        ("шестого", 1),
        ("седьмой", 1),
        ("седьмого", 1),
        ("восьмой", 1),
        ("восьмого", 1),
        ("девятый", 1),
        ("девятого", 1),
        ("десятый", 1),
        ("десятого", 1),
        ("одиннадцатый", 1),
        ("двенадцатый", 1),
        ("тринадцатый", 1),
        ("четырнадцатый", 1),
        ("пятнадцатый", 1),
        ("шестнадцатый", 1),
        ("семнадцатый", 1),
        ("восемнадцатый", 2),
        ("девятнадцатый", 2),
        ("двадцатый", 1),
        ("тридцатый", 1),
        ("сороковой", 3),
        ("пятидесятый", 3),
        ("шестидесятый", 3),
        ("семидесятый", 3),
        ("восьмидесятый", 3),
        ("девяностый", 2),
        ("сотый", 0),
        ("двухсотый", 1),
        ("трёхсотый", 1),
        ("четырёхсотый", 2),
        ("пятисотый", 2),
        ("тысячный", 0),
        ("января", 2),
        ("февраля", 2),
        ("марта", 0),
        ("апреля", 1),
        ("мая", 0),
        ("июня", 1),
        ("июля", 1),
        ("августа", 0),
        ("сентября", 2),
        ("октября", 2),
        ("ноября", 2),
        ("декабря", 2),
    ];
    for (w, s) in stress {
        d.insert_stress(w, *s);
    }
    let gen_stress: &[(&str, usize)] = &[
        ("одна", 1),
        ("одной", 1),
        ("одного", 1),
        ("одному", 1),
        ("одним", 1),
        ("одну", 1),
        ("одни", 1),
        ("двух", 0),
        ("двум", 0),
        ("двумя", 0),
        ("трёх", 0),
        ("трём", 0),
        ("тремя", 0),
        ("четырёх", 1),
        ("пяти", 1),
        ("шести", 1),
        ("семи", 1),
        ("восьми", 1),
        ("девяти", 1),
        ("десяти", 1),
        ("первого", 0),
        ("второго", 1),
        ("третьего", 0),
        ("четвёртого", 1),
        ("пятого", 0),
        ("шестого", 1),
        ("седьмого", 1),
        ("восьмого", 1),
        ("девятого", 1),
        ("десятого", 1),
        ("одиннадцатого", 1),
        ("двенадцатого", 1),
        ("тринадцатого", 1),
        ("четырнадцатого", 1),
        ("пятнадцатого", 1),
        ("шестнадцатого", 1),
        ("семнадцатого", 1),
        ("восемнадцатого", 2),
        ("девятнадцатого", 2),
        ("двадцатого", 0),
        ("тридцатого", 0),
        ("сорокового", 3),
        ("пятидесятого", 3),
        ("шестидесятого", 3),
        ("семидесятого", 3),
        ("восьмидесятого", 3),
        ("девяностого", 2),
        ("сотого", 0),
        ("двухсотого", 1),
        ("трёхсотого", 1),
        ("четырёхсотого", 2),
        ("пятисотого", 2),
        ("тысячного", 0),
    ];
    for (w, s) in gen_stress {
        d.insert_stress(w, *s);
    }
    // Explicit pronunciation overrides for lexical exceptions.
    d.insert_stress("ничего", 2);
    d.insert_stress("его", 1);
    d.insert_stress("него", 1);
    d.insert_stress("чего", 1);
    d.insert_stress("кого", 1);
    d.insert_stress("столица", 1);
    d.insert_stress("столицы", 1);
    d.insert_stress("столице", 1);
    d.load_typed_text(
        DictKind::Stress,
        include_str!("../dicts/ru_stress_overlay.tsv"),
        "builtin:ru_stress_overlay.tsv",
    )
    .expect("builtin stress overlay");
    // Frequent unambiguous forms are available even without a voice pack.
    // Avoid folding unrelated pairs such as все / всё or узнает / узнаёт.
    for marked in [
        "ещё",
        "её",
        "пойдёт",
        "пойдём",
        "пойдёте",
        "идёт",
        "идём",
        "идёте",
        "нажмёт",
        "нажмёте",
        "начнётся",
        "начнём",
        "начнёте",
        "ведёт",
        "ведётся",
        "придёт",
        "пройдёт",
        "пройдём",
        "шёпот",
        "жёлтый",
        "чёрный",
        "зелёный",
        "ребёнок",
        "учёт",
        "учёта",
        "учётная",
        "учётной",
        "учётную",
        "учётные",
        "учётных",
        "отчёт",
        "отчёта",
        "отчёту",
        "отчётом",
        "отчёте",
        "отчёты",
        "отчётов",
        "расчёт",
        "расчёта",
        "счёт",
        "счёта",
        "счётчик",
        "счётчика",
        "подсчёт",
        "подъём",
        "подъёма",
        "съёмка",
        "объём",
        "объёма",
        "объёмом",
        "приём",
        "приёма",
        "приёмник",
        "включён",
        "подключён",
        "отключён",
        "сохранён",
        "удалён",
        "завершён",
        "подтверждён",
        "разрешён",
        "защищён",
        "определён",
        "введён",
        "переведён",
    ] {
        let plain = marked.replace('ё', "е");
        let ordinal = marked
            .chars()
            .take_while(|&c| c != 'ё')
            .filter(|&c| is_vowel_char(c))
            .count();
        d.builtin_yo.insert(plain, ordinal);
    }
    d.rebuild_stress_model();
    d
}

// ---------------------------------------------------------------------------
// Tokenization and number expansion
// ---------------------------------------------------------------------------

fn is_cyrillic_letter(c: char) -> bool {
    matches!(c, 'а'..='я' | 'ё')
}

fn normalize_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        // Keep initials distinct from prepositions and dotted abbreviations.
        // The periods inside a person's name are not sentence boundaries.
        if matches!(c, 'А'..='Я' | 'Ё')
            && !text[..i].ends_with(char::is_alphabetic)
            && matches!(chars.peek(), Some((_, '.')))
        {
            let after = text[i + c.len_utf8() + 1..].trim_start();
            let label = text[..i]
                .split_whitespace()
                .next_back()
                .is_some_and(|s| is_letter_label(&s.to_lowercase()));
            if !label && after.starts_with(|n| matches!(n, 'А'..='Я' | 'Ё')) {
                out.push(c);
                out.push(' ');
                chars.next();
                continue;
            }
            if after.is_empty() && text[..i].trim_end().ends_with('.') {
                out.push(c);
                continue;
            }
        }
        if c.is_ascii_alphabetic() {
            out.push(c);
        } else if c == '’' {
            out.push('\'');
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn is_month(w: &str) -> bool {
    matches!(
        w,
        "января"
            | "февраля"
            | "марта"
            | "апреля"
            | "мая"
            | "июня"
            | "июля"
            | "августа"
            | "сентября"
            | "октября"
            | "ноября"
            | "декабря"
    )
}

// Limit agreement to unambiguous noun endings and common labels.
// A bare final -о also occurs in prepositions, e.g. «от 1 до 5».
fn neuter_count(word: &str) -> bool {
    word.ends_with("ние")
        || word.ends_with("тие")
        || word.ends_with("вие")
        || matches!(
            word,
            "слово"
                | "окно"
                | "письмо"
                | "число"
                | "место"
                | "поле"
                | "имя"
                | "меню"
                | "устройство"
                | "свойство"
                | "видео"
                | "фото"
        )
}

fn ends_feminine_noun(next: Option<&str>, value: u64) -> bool {
    let Some(w) = next else {
        return false;
    };
    let ws: String = w
        .chars()
        .filter(|c| is_cyrillic_letter(*c))
        .collect::<String>();
    let tail1 = value % 100 != 11 && value % 10 == 1;
    let tail2 = value % 100 != 12 && value % 10 == 2;
    if tail1 {
        // Nominative singular after 1/21/...: feminine nouns end in -а/-я.
        ws.ends_with('а') || ws.ends_with('я')
    } else if tail2 {
        // Genitive singular after 2/22/...: feminine nouns end in -ы/-и,
        // masculine/neuter nouns end in -а/-я (два часа, два окна).
        ws.ends_with('ы') || ws.ends_with('и')
    } else {
        false
    }
}

fn number_form(dict: &Dictionary, key: &str, idx: usize, fallback: &str) -> String {
    if let Some(forms) = dict.numbers.get(key) {
        if let Some(form) = forms.get(idx).or_else(|| forms.first()) {
            if !form.is_empty() {
                return form.clone();
            }
        }
    }
    fallback.to_string()
}

fn plural_form_index(k: u64) -> usize {
    let tail = k % 100;
    if (11..=14).contains(&tail) {
        2
    } else {
        match k % 10 {
            1 => 0,
            2..=4 => 1,
            _ => 2,
        }
    }
}

fn scale_word(dict: &Dictionary, key: &str, k: u64, one: &str, few: &str, many: &str) -> String {
    let idx = plural_form_index(k);
    let fallback = match idx {
        0 => one,
        1 => few,
        _ => many,
    };
    number_form(dict, key, idx, fallback)
}

fn units_word(dict: &Dictionary, n: u32, feminine: bool) -> String {
    let fallback = match n {
        0 => "ноль",
        1 => {
            if feminine {
                "одна"
            } else {
                "один"
            }
        }
        2 => {
            if feminine {
                "две"
            } else {
                "два"
            }
        }
        3 => "три",
        4 => "четыре",
        5 => "пять",
        6 => "шесть",
        7 => "семь",
        8 => "восемь",
        9 => "девять",
        10 => "десять",
        11 => "одиннадцать",
        12 => "двенадцать",
        13 => "тринадцать",
        14 => "четырнадцать",
        15 => "пятнадцать",
        16 => "шестнадцать",
        17 => "семнадцать",
        18 => "восемнадцать",
        19 => "девятнадцать",
        _ => "",
    };
    let idx = if (n == 1 || n == 2) && feminine { 1 } else { 0 };
    number_form(dict, &n.to_string(), idx, fallback)
}

fn tens_word(dict: &Dictionary, n: u32) -> String {
    let fallback = match n {
        2 => "двадцать",
        3 => "тридцать",
        4 => "сорок",
        5 => "пятьдесят",
        6 => "шестьдесят",
        7 => "семьдесят",
        8 => "восемьдесят",
        9 => "девяносто",
        _ => "",
    };
    number_form(dict, &(n * 10).to_string(), 0, fallback)
}

fn hundreds_word(dict: &Dictionary, n: u32) -> String {
    let fallback = match n {
        1 => "сто",
        2 => "двести",
        3 => "триста",
        4 => "четыреста",
        5 => "пятьсот",
        6 => "шестьсот",
        7 => "семьсот",
        8 => "восемьсот",
        9 => "девятьсот",
        _ => "",
    };
    number_form(dict, &(n * 100).to_string(), 0, fallback)
}

fn cardinal_triplet(dict: &Dictionary, n: u32, feminine: bool) -> Vec<String> {
    let mut v = Vec::new();
    let h = n / 100;
    let r = n % 100;
    if h > 0 {
        v.push(hundreds_word(dict, h));
    }
    if r >= 20 {
        v.push(tens_word(dict, r / 10));
        let u = r % 10;
        if u > 0 {
            v.push(units_word(dict, u, feminine));
        }
    } else if r > 0 {
        v.push(units_word(dict, r, feminine));
    }
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrdinalForm {
    MascNom = 0,
    NeutNom = 1,
    FemNom = 2,
    Gen = 3,
    Prep = 4,
    Dat = 5,
    Instr = 6,
    PlNom = 7,
    PlGen = 8,
}

impl OrdinalForm {
    fn idx(self) -> usize {
        self as usize
    }
}

const THOUSAND_FORMS: [&str; 9] = [
    "тысячный",
    "тысячное",
    "тысячная",
    "тысячного",
    "тысячном",
    "тысячному",
    "тысячным",
    "тысячные",
    "тысячных",
];

fn ordinal_small_fallback(n: u32) -> &'static str {
    match n {
        0 => "нулевого",
        1 => "первого",
        2 => "второго",
        3 => "третьего",
        4 => "четвёртого",
        5 => "пятого",
        6 => "шестого",
        7 => "седьмого",
        8 => "восьмого",
        9 => "девятого",
        10 => "десятого",
        11 => "одиннадцатого",
        12 => "двенадцатого",
        13 => "тринадцатого",
        14 => "четырнадцатого",
        15 => "пятнадцатого",
        16 => "шестнадцатого",
        17 => "семнадцатого",
        18 => "восемнадцатого",
        19 => "девятнадцатого",
        20 => "двадцатого",
        30 => "тридцатого",
        40 => "сорокового",
        50 => "пятидесятого",
        60 => "шестидесятого",
        70 => "семидесятого",
        80 => "восьмидесятого",
        90 => "девяностого",
        100 => "сотого",
        200 => "двухсотого",
        300 => "трёхсотого",
        400 => "четырёхсотого",
        500 => "пятисотого",
        600 => "шестисотого",
        700 => "семисотого",
        800 => "восьмисотого",
        900 => "девятисотого",
        _ => "",
    }
}

fn ordinal_form_word(dict: &Dictionary, key: &str, form: OrdinalForm, fallback: &str) -> String {
    number_form(dict, key, form.idx(), fallback)
}

fn ordinal_component_form(dict: &Dictionary, n: u32, form: OrdinalForm) -> String {
    // Declinable ordinal for 0..=999 in the requested 9-form slot.
    let h = n / 100;
    let r = n % 100;
    let mut parts: Vec<String> = Vec::new();
    if h > 0 {
        if r == 0 {
            let key = format!("ord_{}", h * 100);
            let fallback = ordinal_small_fallback(h * 100);
            return ordinal_form_word(dict, &key, form, fallback);
        }
        parts.push(hundreds_word(dict, h));
    }
    if r == 0 {
        return ordinal_form_word(dict, "ord_0", form, ordinal_small_fallback(0));
    }
    if r >= 20 {
        let t = r / 10;
        let u = r % 10;
        if u == 0 {
            let key = format!("ord_{}", t * 10);
            let fallback = ordinal_small_fallback(t * 10);
            parts.push(ordinal_form_word(dict, &key, form, fallback));
        } else {
            parts.push(tens_word(dict, t));
            let key = format!("ord_{u}");
            let fallback = ordinal_small_fallback(u);
            parts.push(ordinal_form_word(dict, &key, form, fallback));
        }
    } else {
        let key = format!("ord_{r}");
        let fallback = ordinal_small_fallback(r);
        parts.push(ordinal_form_word(dict, &key, form, fallback));
    }
    parts.join(" ")
}

fn split_words(s: &str) -> Vec<String> {
    s.split_whitespace().map(|w| w.to_string()).collect()
}

fn number_to_words(
    dict: &Dictionary,
    n: u64,
    ordinal: Option<OrdinalForm>,
    feminine_one_two: bool,
) -> Vec<String> {
    if n == 0 {
        return vec![match ordinal {
            Some(form) => ordinal_form_word(dict, "ord_0", form, ordinal_small_fallback(0)),
            None => number_form(dict, "0", 0, "ноль"),
        }];
    }
    let billions = (n / 1_000_000_000) % 1000;
    let millions = (n / 1_000_000) % 1000;
    let thousands = (n / 1000) % 1000;
    let units = n % 1000;
    let mut parts: Vec<String> = Vec::new();

    for (scale, one, few, many) in [
        (
            1_000_000_000_000_000_000,
            "квинтиллион",
            "квинтиллиона",
            "квинтиллионов",
        ),
        (
            1_000_000_000_000_000,
            "квадриллион",
            "квадриллиона",
            "квадриллионов",
        ),
        (1_000_000_000_000, "триллион", "триллиона", "триллионов"),
    ] {
        let group = (n / scale) % 1000;
        if group != 0 {
            parts.extend(cardinal_triplet(dict, group as u32, false));
            parts.push(scale_word(dict, &scale.to_string(), group, one, few, many));
        }
    }
    if billions > 0 {
        parts.extend(cardinal_triplet(dict, billions as u32, false));
        parts.push(scale_word(
            dict,
            "1000000000",
            billions,
            "миллиард",
            "миллиарда",
            "миллиардов",
        ));
    }
    if millions > 0 {
        parts.extend(cardinal_triplet(dict, millions as u32, false));
        parts.push(scale_word(
            dict,
            "1000000",
            millions,
            "миллион",
            "миллиона",
            "миллионов",
        ));
    }
    if thousands > 0 {
        if let Some(form) = ordinal {
            if units == 0 && n < 1_000_000 {
                // Ordinal thousands: 1000 -> тысячный, 2000 -> двухтысячный,
                // 24 000 -> fallback "двадцать четыре тысячи" + adjectival form.
                let key = format!("ord_{}", thousands as u64 * 1000);
                let fallback = if thousands == 1 {
                    THOUSAND_FORMS[form.idx()].to_string()
                } else {
                    format!(
                        "{} {}",
                        cardinal_triplet(dict, thousands as u32, true).join(" "),
                        THOUSAND_FORMS[form.idx()]
                    )
                };
                let word = number_form(dict, &key, form.idx(), &fallback);
                return split_words(&word);
            }
        }
        if thousands != 1 {
            parts.extend(cardinal_triplet(dict, thousands as u32, true));
        }
        parts.push(scale_word(
            dict,
            "1000",
            thousands,
            "тысяча",
            "тысячи",
            "тысяч",
        ));
    }
    if units > 0 {
        if let Some(form) = ordinal {
            let s = ordinal_component_form(dict, units as u32, form);
            parts.extend(split_words(&s));
        } else {
            parts.extend(cardinal_triplet(dict, units as u32, feminine_one_two));
        }
    } else if let Some(form) = ordinal {
        if n < 1000 {
            parts.push(ordinal_form_word(
                dict,
                "ord_0",
                form,
                ordinal_small_fallback(0),
            ));
        }
    }
    parts
}

// ---------------------------------------------------------------------------
// Ordinal context selection and punctuation rewriting
// ---------------------------------------------------------------------------

fn word_lower_cyr(w: &str) -> String {
    w.chars()
        .filter(|c| is_cyrillic_letter(*c))
        .collect::<String>()
}

fn looks_plural_word(w: &str) -> bool {
    let w = word_lower_cyr(w);
    if w.is_empty() {
        return false;
    }
    if w.ends_with("ые") || w.ends_with("ие") || w.ends_with("ых") || w.ends_with("их") {
        return true;
    }
    // Adjectival/plural endings, excluding common singular feminine nouns in -а/-я.
    w.ends_with('ы') || (w.ends_with('и') && !w.ends_with("ции"))
}

fn looks_instrumental_word(w: &str) -> bool {
    let w = word_lower_cyr(w);
    w.ends_with("ом")
        || w.ends_with("ем")
        || w.ends_with("ой")
        || w.ends_with("ей")
        || w.ends_with("ью")
}

fn year_form_for_next(next: &str, prev_prep: Option<&str>) -> Option<OrdinalForm> {
    let _ = prev_prep;
    Some(match next {
        "год" => OrdinalForm::MascNom,
        "года" => OrdinalForm::Gen,
        "году" => OrdinalForm::Prep,
        "годе" => OrdinalForm::Prep,
        "годом" => OrdinalForm::Instr,
        "годы" => OrdinalForm::PlNom,
        "лет" | "годов" | "годах" | "годам" | "годами" => {
            OrdinalForm::PlGen
        }
        "век" => OrdinalForm::MascNom,
        "века" => OrdinalForm::Gen,
        "веку" => OrdinalForm::Prep,
        "веке" => OrdinalForm::Prep,
        "веком" => OrdinalForm::Instr,
        "века́" => OrdinalForm::Gen,
        "веков" | "веках" | "векам" | "веками" => OrdinalForm::PlGen,
        "веки" => OrdinalForm::PlNom,
        "число" => OrdinalForm::NeutNom,
        "числа" => OrdinalForm::Gen,
        "числу" => OrdinalForm::Dat,
        "числом" => OrdinalForm::Instr,
        "числе" => OrdinalForm::Prep,
        "место" => OrdinalForm::NeutNom,
        "места" => OrdinalForm::Gen,
        "месту" => OrdinalForm::Dat,
        "местом" => OrdinalForm::Instr,
        "месте" => OrdinalForm::Prep,
        "местам" | "местами" | "местах" | "мест" => OrdinalForm::PlGen,
        "места_pl" => OrdinalForm::PlNom,
        _ => return None,
    })
}

fn month_word(dict: &Dictionary, month: u32, genitive: bool) -> String {
    let fallback = match month {
        1 => {
            if genitive {
                "января"
            } else {
                "январь"
            }
        }
        2 => {
            if genitive {
                "февраля"
            } else {
                "февраль"
            }
        }
        3 => {
            if genitive {
                "марта"
            } else {
                "март"
            }
        }
        4 => {
            if genitive {
                "апреля"
            } else {
                "апрель"
            }
        }
        5 => {
            if genitive {
                "мая"
            } else {
                "май"
            }
        }
        6 => {
            if genitive {
                "июня"
            } else {
                "июнь"
            }
        }
        7 => {
            if genitive {
                "июля"
            } else {
                "июль"
            }
        }
        8 => {
            if genitive {
                "августа"
            } else {
                "август"
            }
        }
        9 => {
            if genitive {
                "сентября"
            } else {
                "сентябрь"
            }
        }
        10 => {
            if genitive {
                "октября"
            } else {
                "октябрь"
            }
        }
        11 => {
            if genitive {
                "ноября"
            } else {
                "ноябрь"
            }
        }
        12 => {
            if genitive {
                "декабря"
            } else {
                "декабрь"
            }
        }
        _ => return String::new(),
    };
    let key = format!("month_{month}");
    number_form(dict, &key, if genitive { 1 } else { 0 }, fallback)
}

fn scale_time_word(dict: &Dictionary, key: &str, n: u64, fallback: &str) -> String {
    number_form(dict, key, plural_form_index(n), fallback)
}

fn clock_words(dict: &Dictionary, h: u32, m: u32, sec: Option<u32>, out: &mut Vec<String>) {
    let mut hw = number_to_words(dict, h as u64, None, false);
    hw.push(scale_time_word(dict, "hour", h as u64, "час"));
    out.extend(hw);
    let mut mw = number_to_words(dict, m as u64, None, true);
    mw.push(scale_time_word(dict, "minute", m as u64, "минута"));
    out.extend(mw);
    if let Some(s) = sec {
        let mut sw = number_to_words(dict, s as u64, None, true);
        sw.push(scale_time_word(dict, "second", s as u64, "секунда"));
        out.extend(sw);
    }
}

fn date_words(
    dict: &Dictionary,
    day: u32,
    month: u32,
    year: Option<u32>,
    day_form: OrdinalForm,
    out: &mut Vec<String>,
) {
    out.extend(number_to_words(dict, day as u64, Some(day_form), false));
    let mw = month_word(dict, month, true);
    if !mw.is_empty() {
        out.extend(split_words(&mw));
    }
    if let Some(y) = year {
        out.extend(number_to_words(
            dict,
            y as u64,
            Some(OrdinalForm::Gen),
            false,
        ));
        out.push("года".to_string());
    }
}

fn fraction_denominator(dict: &Dictionary, digits: usize) -> Option<(String, String)> {
    // (singular feminine, plural genitive)
    match digits {
        1 => Some((
            number_form(dict, "frac_1", 0, "десятая"),
            number_form(dict, "frac_1", 1, "десятых"),
        )),
        2 => Some((
            number_form(dict, "frac_2", 0, "сотая"),
            number_form(dict, "frac_2", 1, "сотых"),
        )),
        3 => Some((
            number_form(dict, "frac_3", 0, "тысячная"),
            number_form(dict, "frac_3", 1, "тысячных"),
        )),
        4 => {
            let f = number_form(dict, "frac_4", 0, "десятитысячных");
            Some((f.clone(), f))
        }
        5 => Some(("стотысячная".into(), "стотысячных".into())),
        6 => Some(("миллионная".into(), "миллионных".into())),
        _ => None,
    }
}

fn decimal_words(dict: &Dictionary, int_part: u64, frac: &str, out: &mut Vec<String>) {
    out.extend(number_to_words(dict, int_part, None, true));
    let whole = if int_part % 10 == 1 && int_part % 100 != 11 {
        number_form(dict, "whole_one", 0, "целая")
    } else {
        number_form(dict, "whole_many", 0, "целых")
    };
    out.push(whole);
    let digits = frac.len();
    if let Some((sing, plur)) = fraction_denominator(dict, digits) {
        if let Ok(num) = frac.parse::<u64>() {
            out.extend(number_to_words(dict, num, None, true));
            let one = num % 10 == 1 && num % 100 != 11;
            out.push(if one { sing } else { plur });
            return;
        }
    }
    // Fallback for very long fractional parts: read digits individually.
    for ch in frac.chars() {
        if let Some(d) = ch.to_digit(10) {
            out.extend(number_to_words(dict, d as u64, None, false));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrdSuffix {
    Exact(OrdinalForm),
    AmbiguousM,
    AmbiguousE,
    FemOblique,
}

fn parse_ordinal_suffix(rest: &str) -> Option<(OrdSuffix, usize)> {
    // Longest suffix first (ASCII byte lengths; Cyrillic chars are 2 bytes).
    const TABLE: &[(&str, OrdSuffix)] = &[
        ("ого", OrdSuffix::Exact(OrdinalForm::Gen)),
        ("его", OrdSuffix::Exact(OrdinalForm::Gen)),
        ("ому", OrdSuffix::Exact(OrdinalForm::Dat)),
        ("ему", OrdSuffix::Exact(OrdinalForm::Dat)),
        ("ыми", OrdSuffix::Exact(OrdinalForm::PlGen)),
        ("ими", OrdSuffix::Exact(OrdinalForm::PlGen)),
        ("ую", OrdSuffix::FemOblique),
        ("юю", OrdSuffix::FemOblique),
        ("ых", OrdSuffix::Exact(OrdinalForm::PlGen)),
        ("их", OrdSuffix::Exact(OrdinalForm::PlGen)),
        ("ые", OrdSuffix::Exact(OrdinalForm::PlNom)),
        ("ие", OrdSuffix::Exact(OrdinalForm::PlNom)),
        ("ая", OrdSuffix::Exact(OrdinalForm::FemNom)),
        ("ья", OrdSuffix::Exact(OrdinalForm::FemNom)),
        ("яя", OrdSuffix::Exact(OrdinalForm::FemNom)),
        ("ое", OrdSuffix::Exact(OrdinalForm::NeutNom)),
        ("ее", OrdSuffix::Exact(OrdinalForm::NeutNom)),
        ("ой", OrdSuffix::Exact(OrdinalForm::MascNom)),
        ("ей", OrdSuffix::FemOblique),
        ("ый", OrdSuffix::Exact(OrdinalForm::MascNom)),
        ("ий", OrdSuffix::Exact(OrdinalForm::MascNom)),
        ("ом", OrdSuffix::Exact(OrdinalForm::Prep)),
        ("ем", OrdSuffix::Exact(OrdinalForm::Prep)),
        ("ым", OrdSuffix::Exact(OrdinalForm::Instr)),
        ("им", OrdSuffix::Exact(OrdinalForm::Instr)),
        ("го", OrdSuffix::Exact(OrdinalForm::Gen)),
        ("му", OrdSuffix::Exact(OrdinalForm::Dat)),
        ("й", OrdSuffix::Exact(OrdinalForm::MascNom)),
        ("я", OrdSuffix::Exact(OrdinalForm::FemNom)),
        ("е", OrdSuffix::AmbiguousE),
        ("м", OrdSuffix::AmbiguousM),
        ("х", OrdSuffix::Exact(OrdinalForm::PlGen)),
    ];
    for (suf, kind) in TABLE {
        if rest.starts_with(suf) {
            let after = &rest[suf.len()..];
            if after
                .chars()
                .next()
                .map(|c| !is_cyrillic_letter(c))
                .unwrap_or(true)
            {
                return Some((*kind, suf.len()));
            }
        }
    }
    None
}

fn prep_case_hint(prep: &str, next: Option<&str>) -> Option<OrdinalForm> {
    let p = word_lower_cyr(prep);
    if let Some(n) = next {
        let nw = word_lower_cyr(n);
        if is_month(&nw) {
            return Some(match p.as_str() {
                "на" => OrdinalForm::NeutNom,
                "к" | "ко" | "по" => OrdinalForm::Dat,
                "о" | "об" | "обо" | "в" | "во" => OrdinalForm::Prep,
                _ => OrdinalForm::Gen,
            });
        }
    }
    let is_plural = next.map(looks_plural_word).unwrap_or(false);
    if is_plural {
        return Some(match p.as_str() {
            "в" | "во" | "на" | "за" | "под" | "про" | "через" | "сквозь" => {
                OrdinalForm::PlNom
            }
            _ => OrdinalForm::PlGen,
        });
    }
    Some(match p.as_str() {
        "без" | "до" | "для" | "из" | "изо" | "от" | "ото" | "у" | "около" | "возле" | "вокруг"
        | "после" | "кроме" | "ради" | "среди" | "против" | "вместо" | "вне" => {
            OrdinalForm::Gen
        }
        "к" | "ко" | "благодаря" | "согласно" | "вопреки" => {
            OrdinalForm::Dat
        }
        "по" => OrdinalForm::Dat,
        "о" | "об" | "обо" | "при" => OrdinalForm::Prep,
        "над" | "перед" | "пред" | "между" => OrdinalForm::Instr,
        "с" | "со" => {
            if next.map(looks_instrumental_word).unwrap_or(false) {
                OrdinalForm::Instr
            } else {
                OrdinalForm::Gen
            }
        }
        "за" | "под" => {
            if next.map(looks_instrumental_word).unwrap_or(false) {
                OrdinalForm::Instr
            } else if next.map(looks_plural_word).unwrap_or(false) {
                OrdinalForm::PlNom
            } else {
                OrdinalForm::MascNom
            }
        }
        "в" | "во" | "на" => {
            if let Some(n) = next {
                let w = word_lower_cyr(n);
                if year_form_for_next(&w, None)
                    .is_some_and(|f| matches!(f, OrdinalForm::Prep | OrdinalForm::Gen))
                    && matches!(
                        w.as_str(),
                        "году" | "годе" | "веке" | "веку" | "числе" | "месте"
                    )
                {
                    OrdinalForm::Prep
                } else if w.ends_with('е') {
                    OrdinalForm::Prep
                } else if matches!(w.as_str(), "года" | "века" | "числа") {
                    OrdinalForm::Gen
                } else if w.ends_with('у') || w.ends_with('ю') {
                    OrdinalForm::Prep
                } else if looks_plural_word(&w) {
                    OrdinalForm::PlNom
                } else if w.ends_with('а') || w.ends_with('я') {
                    OrdinalForm::FemNom
                } else if w.ends_with('о') || w.ends_with('е') || w.ends_with('ё') {
                    OrdinalForm::NeutNom
                } else {
                    // Accusative masculine inanimate equals nominative.
                    OrdinalForm::MascNom
                }
            } else {
                OrdinalForm::Prep
            }
        }
        "через" | "про" | "сквозь" => OrdinalForm::MascNom,
        _ => return None,
    })
}

fn date_day_form(prev: Option<&str>) -> OrdinalForm {
    let Some(p) = prev else {
        return OrdinalForm::Gen;
    };
    match word_lower_cyr(p).as_str() {
        "к" | "ко" | "по" => OrdinalForm::Dat,
        "о" | "об" | "обо" => OrdinalForm::Prep,
        "на" => OrdinalForm::NeutNom,
        "до" | "от" | "ото" | "из" | "с" | "со" | "после" | "без" | "для" | "около" | "у" => {
            OrdinalForm::Gen
        }
        _ => OrdinalForm::Gen,
    }
}

fn select_ordinal_form(
    prev: Option<&str>,
    next: Option<&str>,
    suffix: Option<OrdSuffix>,
) -> OrdinalForm {
    let next_w = next.map(word_lower_cyr);
    // Explicit integral suffix forms are authoritative; only the ambiguous
    // "-м" / "-е" abbreviations need surrounding context.
    if let Some(suf) = suffix {
        match suf {
            OrdSuffix::Exact(f) => return f,
            OrdSuffix::AmbiguousM => {
                if let Some(p) = prev {
                    match word_lower_cyr(p).as_str() {
                        "с" | "со" | "за" | "под" | "над" | "перед" | "пред" | "между" => {
                            return OrdinalForm::Instr
                        }
                        "к" | "ко" | "по" => return OrdinalForm::Dat,
                        _ => {}
                    }
                }
                if next_w
                    .as_deref()
                    .map(looks_instrumental_word)
                    .unwrap_or(false)
                {
                    return OrdinalForm::Instr;
                }
                return OrdinalForm::Prep;
            }
            OrdSuffix::AmbiguousE => {
                if let Some(n) = next {
                    let nw = word_lower_cyr(n);
                    if !is_month(&nw)
                        && (looks_plural_word(&nw) || nw.ends_with('а') || nw.ends_with('я'))
                    {
                        return OrdinalForm::PlNom;
                    }
                }
                return OrdinalForm::NeutNom;
            }
            OrdSuffix::FemOblique => {
                if let Some(p) = prev {
                    if let Some(f) = prep_case_hint(p, next) {
                        return f;
                    }
                }
                return OrdinalForm::FemNom;
            }
        }
    }
    if let Some(p) = prev {
        if let Some(f) = prep_case_hint(p, next) {
            return f;
        }
    }
    if let Some(n) = next_w.as_deref() {
        if let Some(f) = year_form_for_next(n, prev) {
            return f;
        }
        if is_month(n) {
            return OrdinalForm::Gen;
        }
        if looks_instrumental_word(n) {
            return OrdinalForm::Instr;
        }
        if looks_plural_word(n) {
            return OrdinalForm::PlNom;
        }
        if n.ends_with('а') || n.ends_with('я') || n.ends_with('ь') && n.chars().count() <= 5 {
            // This branch only handles feminine-looking nouns when not matched
            // above; common masculine -ь words are rare in ordinal contexts.
            if n.ends_with('а') || n.ends_with('я') {
                return OrdinalForm::FemNom;
            }
        }
        if n.ends_with('о') || n.ends_with('е') || n.ends_with('ё') {
            return OrdinalForm::NeutNom;
        }
        if n.ends_with('у') || n.ends_with('ю') {
            return OrdinalForm::Dat;
        }
        return OrdinalForm::MascNom;
    }
    OrdinalForm::MascNom
}

fn needs_ordinal_context(prev: Option<&str>, next: Option<&str>) -> bool {
    let _ = prev;
    let Some(n) = next else {
        return false;
    };
    let w = word_lower_cyr(n);
    is_month(&w) || matches!(w.as_str(), "году" | "годе" | "веке" | "веку")
}

// ---------------------------------------------------------------------------
// Word-to-phoneme conversion
// ---------------------------------------------------------------------------

fn is_vowel_char(c: char) -> bool {
    matches!(c, 'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я')
}

fn is_palatalizing(c: char) -> bool {
    matches!(c, 'е' | 'ё' | 'и' | 'ю' | 'я' | 'ь')
}

fn is_hard_consonant_letter(c: char) -> bool {
    matches!(c, 'ж' | 'ш' | 'ц')
}

fn is_always_soft(c: char) -> bool {
    matches!(c, 'ч' | 'щ' | 'й')
}

fn is_consonant_char(c: char) -> bool {
    matches!(
        c,
        'б' | 'в'
            | 'г'
            | 'д'
            | 'ж'
            | 'з'
            | 'й'
            | 'к'
            | 'л'
            | 'м'
            | 'н'
            | 'п'
            | 'р'
            | 'с'
            | 'т'
            | 'ф'
            | 'х'
            | 'ц'
            | 'ч'
            | 'ш'
            | 'щ'
    )
}

fn stress_of_word_ctx(
    word: &str,
    dict: &Dictionary,
    override_stress: Option<usize>,
) -> Option<usize> {
    let chars: Vec<char> = word.chars().collect();
    let vpos: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, &c)| is_vowel_char(c))
        .map(|(i, _)| i)
        .collect();
    if vpos.is_empty() {
        return None;
    }
    if let Some(s) = override_stress {
        return Some(s.min(vpos.len() - 1));
    }
    if let Some(e) = dict.words.get(word) {
        if let Some(s) = e.stress {
            return Some(s.min(vpos.len() - 1));
        }
    }
    if let Some(i) = vpos.iter().position(|&p| chars[p] == 'ё') {
        return Some(i);
    }
    if vpos.len() == 1 {
        return Some(0);
    }
    if !dict.words.contains_key(word)
        && !dict.homographs.contains_key(word)
        && !dict.abbreviations.contains_key(word)
    {
        if let Some(&stress) = dict.pack_stress.get(word) {
            return Some(stress as usize);
        }
        if let Some(stress) = dict.form_index.as_ref().and_then(|index| index.get(word)) {
            return Some(stress);
        }
    }
    // Most -ировать verbs keep и. A smaller class alternates between
    // формирова́ть, формиро́ванный and формирова́ние. Test the full stem
    // so that, for instance, информировать keeps its own accent.
    if let Some((stem, ending)) = word.rsplit_once("ирова") {
        let ending = ending
            .strip_suffix("ся")
            .or_else(|| ending.strip_suffix("сь"))
            .unwrap_or(ending);
        let participle = matches!(
            ending,
            "н" | "на"
                | "но"
                | "ны"
                | "нный"
                | "нная"
                | "нное"
                | "нные"
                | "нного"
                | "нной"
                | "нных"
                | "нному"
                | "нным"
                | "нными"
                | "нную"
                | "нном"
                | "нною"
        );
        if participle
            || ending.starts_with("вш")
            || matches!(
                ending,
                "ть" | "в"
                    | "л"
                    | "ла"
                    | "ло"
                    | "ли"
                    | "ние"
                    | "ния"
                    | "нию"
                    | "нии"
                    | "нием"
                    | "ний"
                    | "ниях"
                    | "ниям"
                    | "ниями"
            )
        {
            let alternating = matches!(
                stem,
                "форм"
                    | "сформ"
                    | "переформ"
                    | "расформ"
                    | "доформ"
                    | "трен"
                    | "натрен"
                    | "потрен"
                    | "вытрен"
                    | "оттрен"
                    | "сорт"
                    | "отсорт"
                    | "рассорт"
                    | "пересорт"
                    | "групп"
                    | "сгрупп"
                    | "разгрупп"
                    | "перегрупп"
                    | "марк"
                    | "промарк"
                    | "замарк"
                    | "перемарк"
                    | "маск"
                    | "замаск"
                    | "демаск"
                    | "прем"
                    | "команд"
            );
            let first = stem.chars().filter(|&c| is_vowel_char(c)).count();
            return Some(
                first
                    + if !alternating {
                        0
                    } else if participle {
                        1
                    } else {
                        2
                    },
            );
        }
    }
    // Rule heuristics.
    if [
        "ение", "ание", "яние", "ения", "ания", "яния", "ении", "ании", "янии",
    ]
    .iter()
    .any(|ending| word.ends_with(ending))
    {
        // stress on the suffix vowel before -ние (е/а/я)
        let idx = vpos.len().saturating_sub(3);
        return Some(idx);
    }
    // Suffix-based stress model learned from the embedded stress lexicon.
    let maxlen = 5.min(chars.len());
    for len in (1..=maxlen).rev() {
        let suf: String = chars[chars.len() - len..].iter().collect();
        if let Some(counts) = dict.suffix_stress.get(&suf) {
            let total: u32 = counts.iter().sum();
            if total >= 2 {
                let mut best_fe = 0usize;
                let mut best_c = 0u32;
                for fe in 1..=5usize {
                    if counts[fe] > best_c {
                        best_c = counts[fe];
                        best_fe = fe;
                    }
                }
                if best_c * 2 >= total && best_fe >= 1 && best_fe <= vpos.len() {
                    return Some(vpos.len() - best_fe);
                }
            }
        }
    }
    if word.ends_with("ой") || word.ends_with('о') {
        return Some(vpos.len() - 1);
    }
    Some(0)
}

/// Resolve context-sensitive homograph stress. Conditional rules win over a
/// `-` default; the caller falls back to the stress dictionary.
fn resolve_homograph_stress(
    word: &str,
    previous_word: Option<&str>,
    prev: Option<&str>,
    next: Option<&str>,
    dict: &Dictionary,
) -> Option<usize> {
    let rules = dict.homographs.get(word)?;
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let mut default = None;
    for rule in rules {
        let is_default = rule.prev.is_none() && rule.next.is_none();
        if is_default {
            if default.is_none() {
                default = Some(rule.stress);
            }
            continue;
        }
        let prev_ok = rule.prev.as_deref().map_or(true, |p| {
            if let Some((first, second)) = p.split_once(' ') {
                previous_word.is_some_and(|w| same(first, w))
                    && prev.is_some_and(|w| same(second, w))
            } else {
                prev.is_some_and(|w| same(p, w))
            }
        });
        let next_ok = rule
            .next
            .as_deref()
            .map_or(true, |n| next.map_or(false, |w| same(n, w)));
        if prev_ok && next_ok {
            return Some(rule.stress);
        }
    }
    default
}

fn consonant_raw(c: char, soft: bool) -> Option<char> {
    let pair = match c {
        'п' => ('p', 'P'),
        'б' => ('b', 'B'),
        'т' => ('t', 'T'),
        'д' => ('d', 'D'),
        'к' => ('k', 'K'),
        'г' => ('g', 'G'),
        'ф' => ('f', 'F'),
        'в' => ('v', 'V'),
        'м' => ('m', 'M'),
        'н' => ('n', 'N'),
        'л' => ('l', 'L'),
        'р' => ('r', 'R'),
        'с' => ('s', 'C'),
        'з' => ('z', 'w'),
        'х' => ('x', 'X'),
        _ => {
            return match c {
                'ж' => Some('Z'),
                'ш' => Some('S'),
                'ц' => Some('c'),
                'ч' => Some('Q'),
                'щ' => Some('W'),
                'й' => Some('j'),
                _ => None,
            };
        }
    };
    Some(if soft { pair.1 } else { pair.0 })
}

// Loanwords retaining a hard consonant before е. Keep this independent of
// the stress dictionary so explicit stress marks retain the same consonants.
fn hard_e_in_loanword(word: &str, consonant_index: usize) -> bool {
    // Hardness belongs to a position in the stem. An inflection such as
    // -те in синтезируйте must still palatalize its own consonant.
    match consonant_index {
        0 => {
            ["тест", "тембр", "теннис", "менеджер"]
                .iter()
                .any(|stem| word.starts_with(stem))
                || (word.starts_with("темп") && !word.starts_with("темпер"))
                || (word.starts_with("термин") && !word.starts_with("терминал"))
        }
        2 | 5 if word.starts_with("интерфейсн") => false,
        2 => [
            "тире",
            "кафе",
            "интернет",
            "интерфейс",
            "интервал",
            "интерактив",
            "интерпрет",
            "интервью",
            "интернационал",
            "интерьер",
            "индекс",
            "менеджер",
            "модел",
            "модем",
            "панел",
        ]
        .iter()
        .any(|stem| word.starts_with(stem)),
        3 => {
            word.starts_with("синтез")
                || word.starts_with("синтет")
                || word.starts_with("контейнер")
        }
        4 => word.starts_with("диспле"),
        5 => {
            word.starts_with("интернет") || (word.starts_with("интерфейс") && word != "интерфейса")
        }
        6 => word.starts_with("компьютер") && word != "компьютер",
        _ => false,
    }
}

fn raw_devoice(c: char) -> Option<char> {
    match c {
        'b' => Some('p'),
        'B' => Some('P'),
        'd' => Some('t'),
        'D' => Some('T'),
        'g' => Some('k'),
        'G' => Some('K'),
        'v' => Some('f'),
        'V' => Some('F'),
        'z' => Some('s'),
        'w' => Some('C'),
        'Z' => Some('S'),
        _ => None,
    }
}
fn raw_voice(c: char) -> Option<char> {
    match c {
        'p' => Some('b'),
        'P' => Some('B'),
        't' => Some('d'),
        'T' => Some('D'),
        'k' => Some('g'),
        'K' => Some('G'),
        'f' => Some('v'),
        'F' => Some('V'),
        's' => Some('z'),
        'C' => Some('w'),
        'S' => Some('Z'),
        _ => None,
    }
}
fn is_obstruent_raw(c: char) -> bool {
    matches!(
        c,
        'b' | 'B'
            | 'd'
            | 'D'
            | 'g'
            | 'G'
            | 'v'
            | 'V'
            | 'z'
            | 'w'
            | 'Z'
            | 'p'
            | 'P'
            | 't'
            | 'T'
            | 'k'
            | 'K'
            | 'f'
            | 'F'
            | 's'
            | 'S'
            | 'C'
            | 'c'
            | 'Q'
            | 'x'
            | 'X'
            | 'W'
    )
}
fn is_voiced_raw(c: char) -> bool {
    matches!(
        c,
        'b' | 'B' | 'd' | 'D' | 'g' | 'G' | 'v' | 'V' | 'z' | 'w' | 'Z'
    )
}

/// Utterance-level Russian voicing assimilation and final devoicing on raw phones.
pub fn apply_voicing_chars(cs: &mut [char]) {
    if let Some(last) = cs.last_mut().copied() {
        if let Some(dv) = raw_devoice(last) {
            if let Some(slot) = cs.last_mut() {
                *slot = dv;
            }
        }
    }
    if cs.len() >= 2 {
        for i in (0..cs.len() - 1).rev() {
            let cur = cs[i];
            let nxt = cs[i + 1];
            if is_obstruent_raw(cur) && is_obstruent_raw(nxt) {
                if matches!(nxt, 'v' | 'V') {
                    continue;
                }
                if is_voiced_raw(nxt) {
                    if !is_voiced_raw(cur) {
                        if let Some(v) = raw_voice(cur) {
                            cs[i] = v;
                        }
                    }
                } else if is_voiced_raw(cur) {
                    if let Some(dv) = raw_devoice(cur) {
                        cs[i] = dv;
                    }
                }
            }
        }
    }
    if cs.len() >= 2 {
        for i in 0..cs.len() - 1 {
            if matches!(cs[i], 'v' | 'V')
                && is_obstruent_raw(cs[i + 1])
                && !is_voiced_raw(cs[i + 1])
                && !matches!(cs[i + 1], 'v' | 'V')
            {
                if let Some(dv) = raw_devoice(cs[i]) {
                    cs[i] = dv;
                }
            }
        }
    }
}

/// Apply Russian word-boundary changes after voicing (e.g. ть + дь in
/// «отменить действие»). Compact all three parallel tracks together.
/// This runs on a single pause-delimited fragment before streaming splits.
pub(crate) fn connect_words(
    phones: &mut Vec<char>,
    ends: &mut Vec<bool>,
    features: &mut Vec<PhoneFeatures>,
) {
    let ordinary = |f: PhoneFeatures| !f.english && !f.fixed && f.spelled.is_none();
    let mut write = 0;
    for read in 0..phones.len() {
        let mut phone = phones[read];
        let mut feature = features[read];
        if write > 0 && ends[write - 1] && ordinary(features[write - 1]) && ordinary(feature) {
            let prev = phones[write - 1];
            let hard = matches!(
                prev,
                'p' | 'b'
                    | 't'
                    | 'd'
                    | 'k'
                    | 'g'
                    | 's'
                    | 'z'
                    | 'f'
                    | 'v'
                    | 'x'
                    | 'c'
                    | 'S'
                    | 'Z'
                    | 'n'
                    | 'l'
                    | 'm'
                    | 'r'
            );
            let soft = matches!(
                prev,
                'P' | 'B'
                    | 'T'
                    | 'D'
                    | 'K'
                    | 'G'
                    | 'C'
                    | 'w'
                    | 'F'
                    | 'V'
                    | 'X'
                    | 'Q'
                    | 'W'
                    | 'N'
                    | 'L'
                    | 'M'
                    | 'R'
                    | 'j'
            );
            let linked = soft && !feature.question_onset;
            let preceding = features[write - 1];
            let mut merge = false;
            match (prev, phone) {
                // Initial и and э follow the preceding consonant's
                // hardness even at the onset of a question rise.
                (_, 'i') if hard => phone = 'y',
                (_, '$') if hard => phone = 'I',
                (_, 'E') if soft => phone = 'e',
                (_, 'I') if soft => phone = '$',
                (_, 'u') if linked => phone = 'U',
                (_, 'J') if linked => phone = 'Y',
                (_, 'a') if linked => phone = 'A',
                (_, 'o') if linked => phone = 'O',
                // A weak final и can share the next word's vowel in
                // папки игр. Other reduced endings (введите имя)
                // contract only before another weak vowel in the group.
                ('i', 'i' | '$') if preceding.final_i => {
                    // Preserve the accent in найти и заменить.
                    if phone == '$' {
                        phone = 'i';
                        feature.stressed = true;
                    }
                    merge = true;
                }
                ('$' | 'I', '$' | 'i')
                    if !preceding.lengthened
                        && (preceding.final_i
                            || (prev == '$' && phone == '$' && !feature.question_onset)) =>
                {
                    if prev == 'I' {
                        phone = if phone == 'i' { 'y' } else { 'I' };
                    }
                    merge = true;
                }
                ('c', 's') => phones[write - 1] = 't',
                ('x', next) if is_voiced_raw(next) && !matches!(next, 'v' | 'V') => {
                    phones[write - 1] = 'h'
                }
                // One closure or frication for an identical pair. Keep
                // the released consonant with the word that follows it.
                (a, b) if a == b && (hard || soft) && a != 'j' => {
                    merge = true;
                }
                _ => {}
            }
            if merge {
                write -= 1;
                if write > 0 {
                    ends[write - 1] = true;
                }
                feature.lengthened = true;
            }
        }
        phones[write] = phone;
        ends[write] = ends[read];
        features[write] = feature;
        write += 1;
    }
    phones.truncate(write);
    ends.truncate(write);
    features.truncate(write);
}

pub(crate) fn apply_word_voicing(cs: &mut [char], ends: &[bool], features: &[PhoneFeatures]) {
    let english = features.first().is_some_and(|f| f.english);
    if english {
        // A Latin word is pronounced as a self-contained accented word;
        // its final obstruents and clusters have the same voiced/unvoiced
        // alternations as the Russian phone inventory.
        let mut start = 0;
        for i in 0..cs.len() {
            if ends[i] || i + 1 == cs.len() {
                apply_voicing_chars(&mut cs[start..=i]);
                start = i + 1;
            }
        }
        return;
    }

    apply_voicing_chars(cs);
    let mut start = 0;
    for i in 0..cs.len().saturating_sub(1) {
        if !ends[i] {
            continue;
        }
        let next = cs[i + 1];
        // A weak preposition joins the following word. Its final
        // consonant still assimilates before an obstruent in that word.
        if i > start
            && !features[i].proclitic
            && (!is_obstruent_raw(next) || matches!(next, 'v' | 'V'))
        {
            if let Some(devoiced) = raw_devoice(cs[i]) {
                cs[i] = devoiced;
            }
        }
        start = i + 1;
    }
}

// Across a language switch, let a voiced stop in a letter name
// carry its voicing back through the preceding Russian cluster.
pub(crate) fn voice_before_initial(cs: &mut [char], next: char) {
    if !is_voiced_raw(next) || matches!(next, 'v' | 'V') {
        return;
    }
    for ch in cs.iter_mut().rev() {
        if !is_obstruent_raw(*ch) || matches!(*ch, 'v' | 'V') {
            break;
        }
        if let Some(voiced) = raw_voice(*ch) {
            *ch = voiced;
        }
    }
}

/// String-slice wrapper used by external callers/tests.
pub fn apply_voicing_raw(phones: &mut Vec<String>) {
    let mut cs: Vec<char> = phones.iter().filter_map(|s| s.chars().next()).collect();
    apply_voicing_chars(&mut cs);
    for (p, ch) in phones.iter_mut().zip(cs.into_iter()) {
        *p = ch.to_string();
    }
}

/// Convert a single word (Cyrillic, lowercase) to Zarya raw phones.
/// No word-level voicing is applied here; callers call `apply_voicing_raw`
/// on the utterance phone sequence so cross-word sandhi matches the engine.
fn word_to_phones_ctx(
    word: &str,
    dict: &Dictionary,
    previous_word: Option<&str>,
    prev: Option<&str>,
    next: Option<&str>,
    lengthened: &mut Vec<usize>,
) -> Vec<(String, bool)> {
    fn raw_sequence(s: &str) -> Vec<(String, bool)> {
        s.chars()
            .map(|c| (c.to_string(), crate::selector::is_stressed_vowel_raw(c)))
            .collect()
    }
    let mut vowel_count = 0usize;
    let mut marked_stress = None;
    let lw: String = word
        .to_lowercase()
        .chars()
        .filter(|&c| {
            if c == '\u{301}' {
                marked_stress = vowel_count.checked_sub(1);
                return false;
            }
            vowel_count += usize::from(is_vowel_char(c));
            true
        })
        .collect();
    let latin = lw.chars().any(|c| c.is_ascii_alphabetic());
    let weak = marked_stress.is_none()
        && next.is_some_and(|s| latin || !matches!(s, "же" | "ли" | "бы"))
        && if latin {
            matches!(
                lw.as_str(),
                "a" | "an"
                    | "the"
                    | "of"
                    | "to"
                    | "in"
                    | "and"
                    | "or"
                    | "for"
                    | "is"
                    | "was"
                    | "are"
                    | "be"
                    | "you"
                    | "your"
            )
        } else {
            matches!(
                lw.as_str(),
                "в" | "во"
                    | "на"
                    | "за"
                    | "по"
                    | "к"
                    | "ко"
                    | "с"
                    | "со"
                    | "о"
                    | "об"
                    | "обо"
                    | "над"
                    | "перед"
                    | "передо"
                    | "пред"
                    | "через"
                    | "про"
                    | "при"
                    | "от"
                    | "под"
                    | "мы"
                    | "ты"
                    | "вы"
                    | "до"
                    | "из"
                    | "без"
                    | "для"
                    | "не"
                    | "ни"
                    | "и"
            )
        };
    if latin && lw.len() == 1 && prev.is_some_and(|s| s == "плюс" || s.eq_ignore_ascii_case("plus"))
    {
        return raw_sequence(crate::english::letter_name(lw.chars().next().unwrap()));
    }
    if latin
        && lw == "read"
        && prev.is_some_and(|p| {
            matches!(
                p.to_ascii_lowercase().as_str(),
                "yesterday" | "already" | "have" | "has" | "had"
            )
        })
    {
        return raw_sequence("REd");
    }
    if let Some(e) = dict.words.get(&lw) {
        if let Some(ph) = e.phones.as_ref().filter(|_| marked_stress.is_none()) {
            let mut ordinal = 0usize;
            let mut english_accent = false;
            return ph
                .iter()
                .map(|p| {
                    let c = p.chars().next().unwrap_or('#');
                    let vowel = crate::selector::is_vowel_raw(c);
                    let stressed = if vowel {
                        let accent = e.stress.map_or_else(
                            || {
                                crate::selector::is_stressed_vowel_raw(c)
                                    && (!latin || !english_accent)
                            },
                            |stress| ordinal == stress,
                        );
                        ordinal += 1;
                        english_accent |= accent;
                        accent
                    } else {
                        false
                    };
                    (p.clone(), stressed && !weak)
                })
                .collect();
        }
    }
    if latin {
        if let Some(phones) = crate::english::inflected(&lw, |base| {
            dict.words.get(base)?.phones.as_ref()?;
            Some(word_to_phones_ctx(
                base,
                dict,
                None,
                None,
                None,
                &mut Vec::new(),
            ))
        }) {
            return phones;
        }
        let mut phones = raw_sequence(&crate::english::fallback(word));
        let mut accent = false;
        for (_, stressed) in &mut phones {
            *stressed &= !accent && !weak;
            accent |= *stressed;
        }
        return phones;
    }
    let fixed_opt: Option<&str> = match lw.as_str() {
        "что" => Some("Sto"),
        "чтобы" => Some("StobI"),
        "чтоб" => Some("Stop"),
        "конечно" => Some("k^NeSn@"),
        "сегодня" => Some("C$vodN$"),
        "пожалуйста" => Some("p^ZalJst@"),
        "россии" => Some("r^Ci"),
        "обо" if weak => Some("^b@"),
        "передо" if weak => Some("P$R$d@"),
        "и" if marked_stress.is_none() => {
            if prev
                .and_then(|s| s.chars().last())
                .is_some_and(|c| is_consonant_char(c) && !is_always_soft(c))
            {
                Some(if weak { "I" } else { "y" })
            } else {
                Some(if weak { "$" } else { "i" })
            }
        }
        _ => None,
    };
    if let Some(s) = fixed_opt {
        let mut phones = raw_sequence(s);
        if weak {
            for (_, stress) in &mut phones {
                *stress = false;
            }
        }
        return phones;
    }
    let homograph =
        marked_stress.or_else(|| resolve_homograph_stress(&lw, previous_word, prev, next, dict));
    let mut w = lw.clone();
    if homograph.is_none() {
        dict.restore_yo(&mut w);
    }
    // In the full adjective and the noun the first syllable has ё.
    // Keep легко́, легка́, легки́ and compounds such as легково́й separate.
    if homograph.is_none()
        && !dict
            .words
            .get(&lw)
            .is_some_and(|entry| entry.stress.is_some())
        && lw.strip_prefix("легк").is_some_and(|end| {
            matches!(
                end,
                "ий" | "ая"
                    | "ое"
                    | "ие"
                    | "им"
                    | "ими"
                    | "их"
                    | "ую"
                    | "ой"
                    | "ою"
                    | "ого"
                    | "ому"
                    | "ом"
                    | "ость"
                    | "ости"
                    | "остью"
                    | "остей"
                    | "остям"
                    | "остями"
                    | "остях"
            )
        })
    {
        w = lw.replacen("легк", "лёгк", 1);
    }
    let stress = stress_of_word_ctx(&w, dict, homograph).unwrap_or(0);
    let exc: [&str; 7] = [
        "много",
        "строго",
        "дорого",
        "долго",
        "немного",
        "намного",
        "недорого",
    ];
    let nchars = w.chars().count();
    if w.ends_with("ого")
        && (nchars > 4 || matches!(w.as_str(), "того" | "кого" | "чего"))
        && !exc.contains(&w.as_str())
    {
        let mut cs: Vec<char> = w.chars().collect();
        let n = cs.len();
        cs[n - 2] = 'в';
        w = cs.into_iter().collect();
    } else if w.ends_with("его") && nchars >= 3 && !exc.contains(&w.as_str()) {
        let mut cs: Vec<char> = w.chars().collect();
        let n = cs.len();
        cs[n - 2] = 'в';
        w = cs.into_iter().collect();
    }
    if marked_stress.is_none() && w.starts_with("щелк") && stress == 0 {
        w = w.replacen("щелк", "щёлк", 1);
    }
    // These stems use a fricative even in forms without a phone override.
    if ["мягк", "мягч", "легк", "лёгк", "легч"]
        .iter()
        .any(|stem| w.starts_with(stem))
    {
        w = w.replacen('г', "х", 1);
    }
    // At the start of ввод and ввести the fricative has one release.
    // Keep softness from the second letter. Do not merge across words.
    if w.starts_with("вво") || w.starts_with("вве") || w.starts_with("ввё") {
        w.remove(0);
    }
    for (a, b) in [
        ("стл", "сл"),
        ("лнц", "нц"),
        ("рдц", "рц"),
        ("здн", "зн"),
        ("стн", "сн"),
        ("вств", "ств"),
    ] {
        w = w.replace(a, b);
    }
    let chars: Vec<char> = w.chars().collect();
    let n = chars.len();
    let mut soft = vec![false; n];
    for i in 0..n {
        let c = chars[i];
        if is_vowel_char(c) || c == 'ь' || c == 'ъ' {
            continue;
        }
        if is_always_soft(c) {
            soft[i] = true;
            continue;
        }
        if is_hard_consonant_letter(c) {
            soft[i] = false;
            continue;
        }
        let hard_e = chars.get(i + 1) == Some(&'е') && hard_e_in_loanword(&lw, i);
        if i + 1 < n && is_palatalizing(chars[i + 1]) && !hard_e {
            soft[i] = true;
        }
    }
    if n >= 2 {
        for i in (0..n - 1).rev() {
            let c = chars[i];
            if c == 'н' && matches!(chars[i + 1], 'т' | 'д') && soft[i + 1] {
                soft[i] = true;
            }
            if c == 'с' || c == 'з' {
                let j = i + 1;
                if matches!(chars[j], 'т' | 'д' | 'с' | 'з' | 'н' | 'л') && soft[j] {
                    soft[i] = true;
                }
            }
        }
    }
    let mut out: Vec<char> = Vec::new();
    let mut stressed_positions = Vec::new();
    let mut prev_phoneme_soft = false;
    let mut i = 0usize;
    let mut vord: i32 = -1;
    while i < n {
        let c = chars[i];
        if c == 'ь' || c == 'ъ' {
            i += 1;
            continue;
        }
        if is_vowel_char(c) {
            vord += 1;
            let stressed = (!weak && vord == stress as i32) || c == 'ё';
            let prev_char = if i > 0 { Some(chars[i - 1]) } else { None };
            let iotable = matches!(c, 'е' | 'ё' | 'ю' | 'я');
            let iotated = iotable
                && match prev_char {
                    None => true,
                    Some(p) => is_vowel_char(p) || p == 'ь' || p == 'ъ' || !is_consonant_char(p),
                };
            let after_soft = iotated
                || (c == 'и' && (i == 0 || prev_char.is_some_and(is_vowel_char)))
                || prev_phoneme_soft;
            let after_hard_sib = matches!(prev_char, Some('ж') | Some('ш') | Some('ц'));
            // Word-initial unstressed а/о retain the open pretonic
            // quality even two or more syllables before the stress.
            let first_pretonic = i == 0 || weak || vord + 1 == stress as i32;
            // Keep the glide before an accent, after a separating sign and
            // initially. Unstressed vowel sequences often have no glide.
            let hiatus = prev_char.is_some_and(is_vowel_char);
            if iotated && (!hiatus || stressed) {
                out.push('j');
            }
            let raw = match c {
                'а' | 'я' if stressed => {
                    if after_soft {
                        'A'
                    } else {
                        'a'
                    }
                }
                'о' | 'ё' if stressed => {
                    if after_soft {
                        'O'
                    } else {
                        'o'
                    }
                }
                // The two pretonic vowels stay separate in these
                // inflections, unlike the usual contracted сообщение.
                'о' if i == 2
                    && matches!(lw.as_str(), "сообщении" | "сообщениях" | "сообщениями") =>
                {
                    '^'
                }
                'о' if prev_char == Some('о') && out.last() == Some(&'@') => {
                    // Weak оо shares one nucleus in сообщение, зоопарк etc.
                    out.pop();
                    if first_pretonic {
                        '^'
                    } else {
                        '@'
                    }
                }
                'о' if hiatus => 'H',
                'я' if prev_char == Some('я') => '@',
                'я' if prev_char == Some('а') && i >= 2 && chars[i - 2] == 'ч' => '@',
                'а' | 'я' | 'о' if after_soft => '$',
                'а' | 'я' | 'о' if first_pretonic => '^',
                'а' | 'я' | 'о' if after_hard_sib && prev_char != Some('ц') => 'I',
                'а' | 'я' | 'о' => '@',
                'у' | 'ю' => match (stressed, after_soft) {
                    (true, true) => 'U',
                    (true, false) => 'u',
                    (false, true) => 'Y',
                    (false, false) => 'J',
                },
                'ы' if stressed => 'y',
                'ы' => 'I',
                'и' if stressed => {
                    if after_soft {
                        'i'
                    } else {
                        'y'
                    }
                }
                'и' if after_soft => '$',
                'и' => 'I',
                'э' if stressed => 'E',
                'э' => 'I',
                'е' if stressed => {
                    if after_soft {
                        'e'
                    } else {
                        'E'
                    }
                }
                'е' if after_soft => '$',
                'е' => 'I',
                _ => '\0',
            };
            // Contract identical weak vowels in -ие, -ия, -ее and -щая.
            // A stressed vowel in быстрее and the rounded ending in -ию
            // keep their separate articulation and their vowel ordinal.
            let contract = prev_char == Some('и')
                || (prev_char == Some('е') && c == 'е')
                || (i >= 2 && chars[i - 2..=i] == ['щ', 'а', 'я']);
            if !stressed && contract && out.last() == Some(&'$') && raw == '$' {
                out.pop();
                lengthened.push(out.len());
            }
            if raw != '\0' {
                if stressed {
                    stressed_positions.push(out.len());
                }
                out.push(raw);
            }
            // Palatalization belongs to the consonant. In a vowel sequence
            // such as -ео or -ио it cannot pass across the first vowel.
            prev_phoneme_soft = false;
            i += 1;
            continue;
        }
        if matches!(c, 'с' | 'з' | 'д' | 'т') && chars.get(i + 1) == Some(&'ч') {
            out.push(if matches!(c, 'с' | 'з') { 'W' } else { 'Q' });
            prev_phoneme_soft = true;
            i += 2;
            continue;
        }
        if (c == 'ж' && i + 1 < n && chars[i + 1] == 'ж')
            || (c == 'з' && i + 1 < n && chars[i + 1] == 'ж')
        {
            out.push('Z');
            prev_phoneme_soft = false;
            i += 2;
            continue;
        }
        // In -тск-, -дск-, -тст- and -дст- the closure and the
        // following sibilant form one affricate, as in детский and
        // подсказка. Keep the two sounds in подсветка and отсылка.
        if matches!(c, 'т' | 'д')
            && chars.get(i + 1) == Some(&'с')
            && matches!(chars.get(i + 2), Some('к' | 'т'))
        {
            out.push('c');
            prev_phoneme_soft = false;
            i += 2;
            continue;
        }
        if c == 'т' && i + 2 < n && chars[i + 1] == 'с' && chars[i + 2] == 'я' {
            out.push('c');
            out.push('@');
            prev_phoneme_soft = false;
            i += 3;
            continue;
        }
        if c == 'т'
            && i + 3 < n
            && chars[i + 1] == 'ь'
            && chars[i + 2] == 'с'
            && chars[i + 3] == 'я'
        {
            out.push('c');
            out.push('@');
            prev_phoneme_soft = false;
            i += 4;
            continue;
        }
        // Adjacent dental stops share one closure, also across the
        // silent sign of an imperative (подтвердить, отдел, ответьте).
        // The released stop determines voicing and palatalization.
        if matches!(c, 'д' | 'т') {
            let release = i + 1 + usize::from(chars.get(i + 1) == Some(&'ь'));
            if let Some(next @ ('д' | 'т')) = chars.get(release).copied() {
                lengthened.push(out.len());
                out.push(consonant_raw(next, soft[release]).unwrap());
                prev_phoneme_soft = soft[release];
                i = release + 1;
                continue;
            }
        }
        if i + 1 < n && chars[i + 1] == c && !matches!(c, 'ь' | 'ъ' | 'в') {
            let soft_i = soft[i] || soft[i + 1];
            if let Some(raw) = consonant_raw(c, soft_i) {
                lengthened.push(out.len());
                out.push(raw);
                prev_phoneme_soft = soft_i && !is_hard_consonant_letter(c);
            }
            i += 2;
            continue;
        }
        if c == 'д' && i + 1 < n && chars[i + 1] == 'ц' {
            i += 1;
            continue;
        }
        if let Some(raw) = consonant_raw(c, soft[i]) {
            out.push(raw);
            let is_soft = soft[i] || is_always_soft(c);
            prev_phoneme_soft = is_soft && !is_hard_consonant_letter(c);
        }
        i += 1;
    }
    out.into_iter()
        .enumerate()
        .map(|(k, ch)| (ch.to_string(), stressed_positions.contains(&k)))
        .collect()
}

/// Expand abbreviations pre-tokenization, longest key first, on word
/// boundaries. Trailing dots inside a matched abbreviation do not split a
/// sentence; a sentence-final abbreviation period is preserved as a pause
/// marker when the abbreviation ended the text.
fn expand_abbreviations(text: &str, dict: &Dictionary) -> String {
    if dict.abbreviations.is_empty() {
        return text.to_string();
    }
    let mut keys: Vec<(&str, &str)> = dict
        .abbreviations
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    keys.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| a.0.cmp(b.0))
    });
    let mut out = String::with_capacity(text.len() + 32);
    let mut i = 0usize;
    while i < text.len() {
        let prev_char = text[..i].chars().next_back();
        let boundary_before = match prev_char {
            None => true,
            Some(c) => !c.is_alphabetic(),
        };
        let mut matched: Option<(usize, &str, &str)> = None;
        if boundary_before && !text[i..].starts_with(|c: char| c.is_ascii_digit()) {
            for (key, expansion) in &keys {
                if key.is_empty()
                    || !text
                        .get(i..i + key.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(key))
                {
                    continue;
                }
                let end = i + key.len();
                // Avoid interpreting initials as address or time units.
                if (*key == "д."
                    && *expansion == "дом"
                    && !text[end..]
                        .trim_start()
                        .starts_with(|c: char| c.is_ascii_digit()))
                    || (*key == "ч."
                        && *expansion == "часов"
                        && !text[..i].trim_end().ends_with(|c: char| c.is_ascii_digit()))
                {
                    continue;
                }
                let boundary_after = match text[end..].chars().next() {
                    None => true,
                    Some(c) => !c.is_alphanumeric(),
                };
                if boundary_after
                    && (!prev_char.is_some_and(|c| c.is_ascii_digit())
                        || dict.numbers.contains_key(*expansion))
                {
                    let expansion = if *key == "см."
                        && *expansion == "смотри"
                        && text[..i].trim_end().ends_with(|c: char| c.is_ascii_digit())
                    {
                        "сантиметров"
                    } else {
                        expansion
                    };
                    matched = Some((end, expansion, key));
                    break;
                }
            }
        }
        if let Some((end, expansion, key)) = matched {
            let before = text[..i].trim_end();
            let after = text[end..].trim_start();
            let name = if expansion == "год"
                && key == "г."
                && after.starts_with(is_cyrillic_letter)
                && !before.ends_with(|c: char| c.is_ascii_digit())
            {
                "город"
            } else if expansion == "год"
                && key == "г."
                && before
                    .split_whitespace()
                    .rev()
                    .nth(1)
                    .is_some_and(|p| matches!(p, "в" | "во"))
                && before.ends_with(|c: char| c.is_ascii_digit())
            {
                "году"
            } else if let Some(forms) = dict.numbers.get(expansion) {
                let prefix = before.trim_end_matches(|c: char| c.is_ascii_digit());
                let digits = &before[prefix.len()..];
                let index = if prefix.ends_with([',', '.'])
                    && prefix[..prefix.len() - 1].ends_with(|c: char| c.is_ascii_digit())
                {
                    1
                } else {
                    let tail = &digits[digits.len().saturating_sub(2)..];
                    tail.parse().map(plural_form_index).unwrap_or(2)
                };
                forms.get(index).map(String::as_str).unwrap_or(expansion)
            } else {
                expansion
            };
            if prev_char.is_some_and(|c| c.is_ascii_digit()) {
                out.push(' ');
            }
            out.push_str(name);
            if key.ends_with('.') && text[end..].trim().is_empty() {
                out.push('.');
            }
            i = end;
        } else {
            let c = text[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

#[derive(Clone, Debug)]
enum TokKind {
    Word(String),
    Measure(char),
    Digits(String),
    Version(Vec<String>),
    Number {
        value: u64,
        suffix: Option<OrdSuffix>,
    },
    Clock {
        h: u32,
        m: u32,
        s: Option<u32>,
    },
    Date {
        day: u32,
        month: u32,
        year: Option<u32>,
    },
    Decimal {
        int: u64,
        frac: String,
    },
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    pause_after: u32,
}

fn tok_surface(kind: &TokKind) -> Option<String> {
    match kind {
        TokKind::Word(w) => Some(w.clone()),
        TokKind::Number { value, .. } => Some(value.to_string()),
        _ => None,
    }
}

// Interrogatives at the end of a phrase can carry a falling accent.
// Only skip enclitics attached to that word. "Почему сейчас?" still
// puts a rising accent on сейчас, while "А почему же?" does not.
fn ends_in_interrogative(tokens: &[Tok]) -> bool {
    for (i, t) in tokens.iter().enumerate().rev() {
        let TokKind::Word(w) = &t.kind else {
            return false;
        };
        if i + 1 < tokens.len() && t.pause_after > 0 {
            return false;
        }
        let clean;
        let word = if w.contains('\u{301}') {
            clean = w.replace('\u{301}', "");
            clean.as_str()
        } else {
            w.as_str()
        };
        match word {
            "же" | "бы" | "ли" => continue,
            "кто" | "что" | "как" | "где" | "когда" | "почему" | "зачем" | "куда" | "откуда"
            | "сколько" | "кому" | "кого" | "кем" | "чему" | "чего" | "чем" | "чей" | "чья"
            | "чьи" | "чьё" | "какой" | "какое" | "какие" | "какого" | "какому" | "каким"
            | "каких" | "какими" | "какую" | "каком" | "неужели" => {
                return true
            }
            _ => return false,
        }
    }
    false
}

fn is_letter_label(s: &str) -> bool {
    matches!(
        s,
        "буква"
            | "букву"
            | "буквы"
            | "буквой"
            | "клавиша"
            | "клавишу"
            | "клавиши"
            | "символ"
            | "пункт"
            | "пункта"
            | "вариант"
            | "нажми"
            | "нажмите"
    )
}

fn parse_numeric_at(
    text: &str,
    pos: usize,
    version_context: bool,
    allow_date: bool,
) -> (TokKind, usize) {
    let b = text.as_bytes();
    let mut p = pos;
    while p < b.len() && b[p].is_ascii_digit() {
        p += 1;
    }
    let mut digits = text[pos..p].to_string();
    if digits.len() <= 3 {
        while let Some(separator) = text[p..].chars().next() {
            if !matches!(separator, ' ' | '\u{a0}' | '\u{202f}') {
                break;
            }
            let start = p + separator.len_utf8();
            let end = start + 3;
            if !text
                .get(start..end)
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
                || b.get(end).is_some_and(|b| b.is_ascii_digit())
            {
                break;
            }
            digits.push_str(&text[start..end]);
            p = end;
        }
    }
    let a_str = digits.as_str();
    let Ok(a_val) = a_str.parse::<u64>() else {
        return (TokKind::Digits(digits), p);
    };
    if b.get(p) == Some(&b'.') {
        let mut end = p;
        let mut components = vec![a_str.to_string()];
        while b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(|c| c.is_ascii_digit()) {
            end += 1;
            let start = end;
            while b.get(end).is_some_and(|c| c.is_ascii_digit()) {
                end += 1;
            }
            components.push(text[start..end].to_string());
        }
        let date_like = components.len() == 3
            && a_str.len() <= 2
            && (1..=31).contains(&a_val)
            && components[1]
                .parse::<u32>()
                .is_ok_and(|m| (1..=12).contains(&m))
            && matches!(components[2].len(), 2 | 4);
        if components.len() >= 2 && version_context || components.len() >= 3 && !date_like {
            return (TokKind::Version(components), end);
        }
    }
    // Clock: H:MM or H:MM:SS (validated ranges; otherwise punctuation wins).
    if p + 1 < b.len() && b[p] == b':' && b[p + 1].is_ascii_digit() {
        let m_start = p + 1;
        let mut q = m_start;
        while q < b.len() && b[q].is_ascii_digit() {
            q += 1;
        }
        let m_str = &text[m_start..q];
        let m_val: u32 = m_str.parse().unwrap_or(99);
        let h_ok = a_str.len() <= 2 && a_val <= 23;
        let m_ok = m_str.len() <= 2 && m_val <= 59;
        if h_ok && m_ok {
            let mut end = q;
            let mut sec = None;
            if end + 1 < b.len() && b[end] == b':' && b[end + 1].is_ascii_digit() {
                let s_start = end + 1;
                let mut r = s_start;
                while r < b.len() && b[r].is_ascii_digit() {
                    r += 1;
                }
                let s_str = &text[s_start..r];
                let s_val: u32 = s_str.parse().unwrap_or(99);
                if s_str.len() <= 2 && s_val <= 59 {
                    sec = Some(s_val);
                    end = r;
                }
            }
            return (
                TokKind::Clock {
                    h: a_val as u32,
                    m: m_val,
                    s: sec,
                },
                end,
            );
        }
    }
    // Decimal comma, dot-date or dot-decimal.
    if p + 1 < b.len() && (b[p] == b'.' || b[p] == b',') && b[p + 1].is_ascii_digit() {
        let sep = b[p];
        let b_start = p + 1;
        let mut q = b_start;
        while q < b.len() && b[q].is_ascii_digit() {
            q += 1;
        }
        let b_str = &text[b_start..q];
        let b_val: u64 = b_str.parse().unwrap_or(0);
        if sep == b'.' {
            // Full dot-date DD.MM.YYYY (also accepts D.M.YYYY).
            if q + 1 < b.len() && b[q] == b'.' && b[q + 1].is_ascii_digit() {
                let c_start = q + 1;
                let mut r = c_start;
                while r < b.len() && b[r].is_ascii_digit() {
                    r += 1;
                }
                let c_str = &text[c_start..r];
                if allow_date
                    && a_str.len() <= 2
                    && b_str.len() <= 2
                    && (1..=31).contains(&a_val)
                    && (1..=12).contains(&b_val)
                    && (c_str.len() == 2 || c_str.len() == 4)
                {
                    let y: u32 = c_str.parse().unwrap_or(0);
                    let year = if c_str.len() == 2 {
                        if y < 50 {
                            2000 + y
                        } else {
                            1900 + y
                        }
                    } else {
                        y
                    };
                    return (
                        TokKind::Date {
                            day: a_val as u32,
                            month: b_val as u32,
                            year: Some(year),
                        },
                        r,
                    );
                }
            }
            // Dot date without year: only unambiguous DD.MM form.
            if allow_date
                && !text[q..].starts_with(['%', '₽', '$', '€', '£', '¥'])
                && a_str.len() == 2
                && b_str.len() == 2
                && (1..=31).contains(&a_val)
                && (1..=12).contains(&b_val)
            {
                return (
                    TokKind::Date {
                        day: a_val as u32,
                        month: b_val as u32,
                        year: None,
                    },
                    q,
                );
            }
            return (
                TokKind::Decimal {
                    int: a_val,
                    frac: b_str.to_string(),
                },
                q,
            );
        }
        return (
            TokKind::Decimal {
                int: a_val,
                frac: b_str.to_string(),
            },
            q,
        );
    }
    // Ordinal suffix after hyphen: 1-й, 21-го, 2024-м, ...
    if p < b.len() && b[p] == b'-' {
        let rest = &text[p + 1..];
        if let Some((suf, used)) = parse_ordinal_suffix(rest) {
            return (
                TokKind::Number {
                    value: a_val,
                    suffix: Some(suf),
                },
                p + 1 + used,
            );
        }
    }
    if a_str.len() > 1 && a_str.starts_with('0') {
        return (TokKind::Digits(digits), p);
    }
    (
        TokKind::Number {
            value: a_val,
            suffix: None,
        },
        p,
    )
}

/// Convert normalized text into synthesis segments.
pub fn text_to_segments(text: &str, dict: &Dictionary) -> Vec<Segment> {
    plan_segments(text, dict)
        .into_iter()
        .map(|p| p.segment)
        .collect()
}

pub(crate) fn plan_segments(text: &str, dict: &Dictionary) -> Vec<PlannedSegment> {
    let symbol = crate::characters::isolated_symbol(text);
    if let Some(phones) = symbol.and_then(crate::characters::letter_phones) {
        // A free vowel already has a natural onset after the leading pause.
        // Keep the separator in initials and spelling runs between words.
        let phones = phones.strip_prefix('?').unwrap_or(phones);
        let items = phones
            .chars()
            .enumerate()
            .map(|(i, c)| {
                TargetItem::Phone(TargetPhone {
                    sym: c.to_string(),
                    words_after: i + 1 == phones.len(),
                })
            })
            .collect();
        return vec![PlannedSegment {
            falling_question: false,
            features: phones
                .chars()
                .map(|c| PhoneFeatures {
                    stressed: crate::selector::is_stressed_vowel_raw(c),
                    ..PhoneFeatures::default()
                })
                .collect(),
            segment: Segment {
                items,
                ..Segment::default()
            },
        }];
    }
    let spoken;
    let text = if let Some(c) = symbol {
        spoken = crate::characters::character_name(c);
        spoken.as_str()
    } else {
        text
    };
    let text = normalize_text(text);
    let text = expand_abbreviations(&text, dict);
    let mut segments: Vec<PlannedSegment> = Vec::new();
    let mut tokens: Vec<Tok> = Vec::new();

    fn spell_abbreviation(word: &str, dict: &Dictionary) -> bool {
        word.len() > 1
            && word.bytes().all(|b| b.is_ascii_alphabetic())
            && !dict
                .words
                .get(&word.to_ascii_lowercase())
                .is_some_and(|entry| entry.phones.is_some())
            && (word.bytes().all(|b| b.is_ascii_uppercase())
                || !word.bytes().any(|b| {
                    matches!(
                        b.to_ascii_lowercase(),
                        b'a' | b'e' | b'i' | b'o' | b'u' | b'y'
                    )
                }))
    }

    fn build_segment(
        tokens: &mut Vec<Tok>,
        dict: &Dictionary,
        trailing_ms: u32,
        question: bool,
        exclaim: bool,
    ) -> PlannedSegment {
        let mut items: Vec<TargetItem> = Vec::new();
        let mut features = Vec::new();
        // A Latin word changes its own pronunciation, never the number
        // grammar of the surrounding Russian voice.
        let ntok = tokens.len();
        // A series of letters has to be identified before voicing
        // assimilation: a final "в" in a list should sound like "вэ".
        // Keep ordinary sequences of function words ("и в", "а я") intact.
        let mut spelled = vec![false; ntok];
        let mut start = 0;
        while start < ntok {
            if matches!(&tokens[start].kind, TokKind::Word(w) if w.starts_with(|c| matches!(c, 'А'..='Я' | 'Ё')))
            {
                spelled[start] = true;
                start += 1;
                continue;
            }
            let mut end = start;
            let mut has_letter_name = false;
            let mut comma_separated = false;
            while let Some(Tok {
                kind: TokKind::Word(w),
                pause_after,
            }) = tokens.get(end)
            {
                if w.chars().count() != 1 || !w.starts_with(is_cyrillic_letter) {
                    break;
                }
                has_letter_name |= !matches!(
                    w.as_str(),
                    "а" | "б" | "в" | "ж" | "и" | "к" | "о" | "с" | "у" | "я"
                );
                end += 1;
                comma_separated |= *pause_after > 0 && tokens.get(end).is_some_and(|t|
                    matches!(&t.kind, TokKind::Word(w) if w.chars().count() == 1 && w.starts_with(is_cyrillic_letter)));
                if *pause_after > 140 {
                    break;
                }
            }
            if end > start {
                // "Нажмите и удерживайте" coordinates two actions. A
                // terminal "нажмите и" can still name the key itself.
                let function_word = end == start + 1
                    && tokens[start].pause_after == 0
                    && matches!(&tokens[start].kind, TokKind::Word(w) if matches!(w.as_str(), "и" | "в" | "с" | "к"))
                    && matches!(tokens.get(end).map(|t| &t.kind), Some(TokKind::Word(w))
                        if w.chars().count() > 1 && !matches!(w.as_str(), "чтобы" | "для" | "дважды" | "ещё" | "еще" | "затем"))
                    && start > 0
                    && matches!(&tokens[start-1].kind, TokKind::Word(w) if matches!(w.as_str(), "нажми" | "нажмите"));
                let named = start > 0
                    && !function_word
                    && matches!(&tokens[start-1].kind, TokKind::Word(w) if is_letter_label(w));
                let enumerated = end - start >= 2
                    && tokens[start..end]
                        .iter()
                        .any(|t| matches!(&t.kind, TokKind::Word(w) if w == "б"));
                if named
                    || has_letter_name
                    || ntok == 1
                    || enumerated
                    || (comma_separated && end - start >= 2)
                {
                    spelled[start..end].fill(true);
                    if named && end - start >= 3 {
                        for k in start + 1..end - 1 {
                            if matches!(&tokens[k].kind, TokKind::Word(w) if w == "и") {
                                spelled[k] = false;
                            }
                        }
                    }
                }
            }
            start = end.max(start + 1);
        }
        let mut cardinal_tail = None;
        for idx in 0..ntok {
            let previous_cardinal: Option<String> = cardinal_tail.take();
            let kind = tokens[idx].kind.clone();
            let pause = tokens[idx].pause_after;
            let prev_surface = if idx > 0 {
                tok_surface(&tokens[idx - 1].kind)
            } else {
                None
            };
            let next_surface = tokens.get(idx + 1).and_then(|t| tok_surface(&t.kind));
            let prev_word = if idx > 0 {
                match &tokens[idx - 1].kind {
                    TokKind::Word(w) => Some(w.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let next_word = tokens.get(idx + 1).and_then(|t| match &t.kind {
                TokKind::Word(w) => Some(w.clone()),
                _ => None,
            });
            // Separate successive product and version fields.
            let pause = if matches!(kind, TokKind::Number { .. } | TokKind::Version(_))
                && next_word.as_deref().is_some_and(|s| {
                    matches!(
                        s.to_lowercase().as_str(),
                        "version" | "build" | "версия" | "сборка"
                    )
                })
                && matches!(
                    tokens.get(idx + 2).map(|t| &t.kind),
                    Some(TokKind::Number { .. } | TokKind::Version(_))
                ) {
                pause.max(140)
            } else {
                pause
            };
            let mut expanded: Vec<String> = Vec::new();
            let mut field_boundaries = Vec::new();
            match kind {
                TokKind::Word(w) if spelled[idx] => {
                    let c = w.to_lowercase().chars().next().unwrap();
                    if let Some(phones) = crate::characters::letter_phones(c) {
                        for (i, sym) in phones.chars().enumerate() {
                            items.push(TargetItem::Phone(TargetPhone {
                                sym: sym.to_string(),
                                words_after: i + 1 == phones.len(),
                            }));
                            features.push(PhoneFeatures {
                                spelled: Some(c),
                                stressed: crate::selector::is_stressed_vowel_raw(sym),
                                ..PhoneFeatures::default()
                            });
                        }
                    } else if c == 'ы' {
                        expanded.push(w);
                    } else {
                        expanded.extend(
                            crate::characters::character_name(c)
                                .split_whitespace()
                                .map(str::to_owned),
                        );
                    }
                }
                TokKind::Word(w) => expanded.push(w),
                TokKind::Measure(symbol) => {
                    let value = match idx.checked_sub(1).map(|p| &tokens[p].kind) {
                        Some(TokKind::Number { value, .. }) => *value,
                        Some(TokKind::Decimal { .. }) => 2,
                        _ => 1,
                    };
                    let (key, one, few, many) = match symbol {
                        '%' => ("percent", "процент", "процента", "процентов"),
                        '₽' => ("ruble", "рубль", "рубля", "рублей"),
                        '$' => ("dollar", "доллар", "доллара", "долларов"),
                        '€' => ("euro", "евро", "евро", "евро"),
                        '£' => ("pound", "фунт", "фунта", "фунтов"),
                        '°' => ("degree", "градус", "градуса", "градусов"),
                        _ => ("yen", "иена", "иены", "иен"),
                    };
                    expanded.push(scale_word(dict, key, value, one, few, many));
                }
                TokKind::Digits(digits) => {
                    expanded.extend(
                        digits
                            .bytes()
                            .map(|d| units_word(dict, (d - b'0') as u32, false)),
                    );
                }
                TokKind::Version(components) => {
                    let ip = prev_word
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("ip"));
                    let major_minor = components.len() == 2 && components[1].len() > 1;
                    for (i, value) in components.iter().enumerate() {
                        if i > 0 && ip {
                            expanded.push("точка".into());
                        } else if i > 0 && major_minor {
                            field_boundaries.push((expanded.len(), 200));
                        }
                        if let Some(number) = value
                            .parse::<u64>()
                            .ok()
                            .filter(|_| value.len() == 1 || !value.starts_with('0'))
                        {
                            expanded.extend(number_to_words(dict, number, None, false));
                        } else {
                            expanded.extend(
                                value
                                    .bytes()
                                    .map(|d| units_word(dict, (d - b'0') as u32, false)),
                            );
                        }
                    }
                }
                TokKind::Number { value, suffix } => {
                    let dated_year = (1000..=9999).contains(&value)
                        && next_word
                            .as_deref()
                            .is_some_and(|w| matches!(w, "год" | "года" | "годом"));
                    let ordinal = if suffix.is_some()
                        || dated_year
                        || needs_ordinal_context(prev_word.as_deref(), next_word.as_deref())
                    {
                        Some(select_ordinal_form(
                            prev_word.as_deref(),
                            next_word.as_deref(),
                            suffix,
                        ))
                    } else {
                        None
                    };
                    let noun = next_word.as_deref().filter(|_| pause == 0);
                    let fem = ends_feminine_noun(noun, value);
                    expanded.extend(number_to_words(dict, value, ordinal, fem));
                    if ordinal.is_none() {
                        if value % 10 == 1 && value % 100 != 11 && noun.is_some_and(neuter_count) {
                            if let Some(last) = expanded.last_mut() {
                                *last = number_form(dict, "1", 2, "одно");
                            }
                        }
                        // A written number and its spoken equivalent must
                        // trigger the same stress in «двадцать три сло́ва».
                        if noun.is_some_and(|s| dict.homographs.contains_key(s)) {
                            cardinal_tail = expanded.last().cloned();
                        }
                    }
                }
                TokKind::Clock { h, m, s }
                    if s.is_some()
                        || matches!(prev_word.as_deref(), Some("в" | "во" | "сейчас"))
                        || prev_word.as_deref().is_some_and(|s| s.is_ascii()) =>
                {
                    expanded.extend(number_to_words(dict, h as u64, None, false));
                    for field in std::iter::once(m).chain(s) {
                        if s.is_some()
                            || field < 10
                            || prev_word.as_deref().is_some_and(|s| s.is_ascii())
                        {
                            field_boundaries.push((expanded.len(), 140));
                        }
                        if field < 10 {
                            expanded.push(units_word(dict, 0, false));
                        }
                        expanded.extend(number_to_words(dict, field as u64, None, false));
                    }
                }
                TokKind::Clock { h, m, s } => clock_words(dict, h, m, s, &mut expanded),
                TokKind::Date { day, month, year } => {
                    let form = date_day_form(prev_word.as_deref());
                    date_words(dict, day, month, year, form, &mut expanded);
                }
                TokKind::Decimal { int, frac } => decimal_words(dict, int, &frac, &mut expanded),
            }
            for (word_idx, w) in expanded.into_iter().enumerate() {
                if let Some(&(_, ms)) = field_boundaries.iter().find(|&&(at, _)| at == word_idx) {
                    items.push(TargetItem::PauseMs(ms));
                    features.push(PhoneFeatures::default());
                }
                let word_key = w.to_lowercase();
                if spell_abbreviation(&w, dict) {
                    for (letter_index, letter) in w.chars().enumerate() {
                        if letter_index > 0 {
                            items.push(TargetItem::PauseMs(260));
                            features.push(PhoneFeatures::default());
                        }
                        // The vowel in a spelled R is reduced between two
                        // other letters. A free-standing R keeps its own name.
                        let name = match letter.to_ascii_lowercase() {
                            'r' if letter_index > 0 && letter_index + 1 < w.len() => "Hr",
                            'r' => "or",
                            _ => crate::english::letter_name(letter),
                        };
                        let count = name.chars().count();
                        for (i, sym) in name.chars().enumerate() {
                            items.push(TargetItem::Phone(TargetPhone {
                                sym: sym.to_string(),
                                words_after: i + 1 == count,
                            }));
                            features.push(PhoneFeatures {
                                english: true,
                                stressed: crate::selector::is_stressed_vowel_raw(sym),
                                spelled: Some(letter.to_ascii_lowercase()),
                                ..PhoneFeatures::default()
                            });
                        }
                    }
                    continue;
                }
                let prev = if idx > 0 && tokens[idx - 1].pause_after > 0 {
                    None
                } else if w.eq_ignore_ascii_case("read")
                    && idx >= 2
                    && tokens[idx - 2].pause_after == 0
                    && prev_surface
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case("i"))
                    && tok_surface(&tokens[idx - 2].kind)
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case("yesterday"))
                {
                    Some("yesterday")
                } else if previous_cardinal.is_some()
                    && !dict.homographs.get(&word_key).is_some_and(|rules| {
                        rules
                            .iter()
                            .any(|rule| rule.prev.as_ref() == prev_surface.as_ref())
                    })
                {
                    previous_cardinal.as_deref()
                } else {
                    prev_surface.as_deref()
                };
                let next = if pause > 0 {
                    None
                } else {
                    next_surface.as_deref()
                };
                let previous_word = if idx >= 2
                    && tokens[idx - 2].pause_after == 0
                    && tokens[idx - 1].pause_after == 0
                {
                    match &tokens[idx - 2].kind {
                        TokKind::Word(w) => Some(w.as_str()),
                        _ => None,
                    }
                } else {
                    None
                };
                let mut lengthened = Vec::new();
                let mut ph =
                    word_to_phones_ctx(&w, dict, previous_word, prev, next, &mut lengthened);
                let latin = w.bytes().any(|b| b.is_ascii_alphabetic());
                let initialism = matches!(word_key.as_str(), "nvda" | "cpu" | "gpu" | "usb");
                let fixed = dict
                    .words
                    .get(&word_key)
                    .is_some_and(|e| e.phones.is_some());
                let spelled = if latin && w.len() == 1 && !fixed {
                    word_key.chars().next()
                } else {
                    None
                };
                if latin
                    && prev.is_some_and(|p| crate::english::retract_initial_i(p, &word_key))
                    && features
                        .last()
                        .is_some_and(|f| f.english && f.spelled.is_none())
                    && matches!(items.last(), Some(TargetItem::Phone(p)) if
                        matches!(p.sym.as_str(), "t" | "d" | "s" | "z" | "n" | "p" | "f" | "v"))
                {
                    if let [(first, _), (last, _)] = ph.as_mut_slice() {
                        if first == "i" && matches!(last.as_str(), "z" | "t") {
                            *first = "y".to_string();
                        }
                    }
                }
                // A weak particle joins its host for prosody only. Keep
                // the lexical boundary for clients that request words.
                if !fixed
                    && matches!(word_key.as_str(), "же" | "бы" | "ли")
                    && matches!(items.last(), Some(TargetItem::Phone(_)))
                {
                    if let Some(host) = features
                        .last_mut()
                        .filter(|f| !f.english && f.spelled.is_none())
                    {
                        host.attach_to_next = true;
                        let weak = if word_key == "ли" { "$" } else { "I" };
                        if let Some(vowel) = ph.last_mut() {
                            *vowel = (weak.to_owned(), false);
                        }
                    }
                }
                // The closure of a final soft т is already present in
                // the following ч. Only join an uninterrupted Russian
                // word pair. Keep the word boundary on the preceding sound.
                if !latin
                    && !fixed
                    && ph.first().is_some_and(|(p, _)| p == "Q")
                    && items.len() >= 2
                    && matches!(items.last(), Some(TargetItem::Phone(p)) if p.words_after && p.sym == "T")
                    && features
                        .last()
                        .is_some_and(|f| !f.english && !f.fixed && f.spelled.is_none())
                {
                    let before = items.len() - 2;
                    if let TargetItem::Phone(p) = &mut items[before] {
                        if !p.words_after {
                            p.words_after = true;
                            items.pop();
                            features.pop();
                        }
                    }
                }
                let proclitic = next.is_some()
                    && matches!(
                        word_key.as_str(),
                        "на" | "во"
                            | "за"
                            | "по"
                            | "ко"
                            | "со"
                            | "до"
                            | "под"
                            | "из"
                            | "без"
                            | "об"
                            | "над"
                            | "про"
                            | "пред"
                            | "перед"
                            | "через"
                    )
                    && !fixed;
                let n = ph.len();
                for (pi, (sym, stressed)) in ph.into_iter().enumerate() {
                    let last = pi + 1 == n;
                    items.push(TargetItem::Phone(TargetPhone {
                        sym,
                        words_after: last,
                    }));
                    features.push(PhoneFeatures {
                        english: latin,
                        fixed,
                        // In об ошибке the initial vowel stays open, but
                        // the final б remains voiced before the next vowel.
                        proclitic: proclitic && pi > 0,
                        attach_to_next: false,
                        final_i: last && word_key.ends_with('и'),
                        question_onset: false,
                        lengthened: lengthened.binary_search(&pi).is_ok(),
                        initialism,
                        stressed,
                        spelled,
                    });
                }
            }
            if pause > 0 {
                items.push(TargetItem::PauseMs(pause));
                features.push(PhoneFeatures::default());
            }
        }
        // The last word carries the question rise. Its onset starts
        // a new prosodic group even if there is no audible pause.
        let falling_question = question && ends_in_interrogative(tokens);
        if question && !falling_question {
            if let Some(last) = items
                .iter()
                .rposition(|t| matches!(t, TargetItem::Phone(_)))
            {
                if let Some(boundary) =
                    items[..last]
                        .iter()
                        .zip(&features)
                        .rposition(|(t, f)| match t {
                            TargetItem::Phone(p) => p.words_after && !f.attach_to_next,
                            TargetItem::PauseMs(_) => true,
                        })
                {
                    features[boundary + 1].question_onset = true;
                }
            }
        }
        // An unstressed preposition and its host share the same stress
        // group. Only the vowel immediately before an accent is open.
        // Work from the final phone plan so explicit marks, numbers and
        // contextual dictionary readings all determine the next stress.
        let mut next_vowel = None;
        for (item, f) in items.iter_mut().zip(&features).rev() {
            match item {
                TargetItem::Phone(p) if !f.english && f.spelled.is_none() => {
                    if f.proclitic && p.sym == "^" && next_vowel == Some(false) {
                        p.sym = "@".into();
                    }
                    if p.sym
                        .chars()
                        .next()
                        .is_some_and(crate::selector::is_vowel_raw)
                    {
                        next_vowel = Some(f.stressed);
                    }
                    if f.question_onset {
                        next_vowel = None;
                    }
                }
                _ => next_vowel = None,
            }
        }
        tokens.clear();
        PlannedSegment {
            falling_question,
            segment: Segment {
                items,
                trailing_pause_ms: trailing_ms,
                question,
                exclaim,
            },
            features,
        }
    }

    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut address_end = 0;
    let mut email = false;
    while i < bytes.len() {
        let c = text[i..].chars().next().unwrap();
        if c.is_ascii_digit() {
            // A leading country code and a following group are separate
            // numbers, even when the groups have thousands-like widths.
            if text[..i].ends_with('+') {
                let mut groups = Vec::new();
                let mut end = i;
                let mut count = 0;
                for group in text[i..].split(' ') {
                    let digits = group.bytes().take_while(u8::is_ascii_digit).count();
                    if digits == 0 || digits > 3 {
                        break;
                    }
                    groups.push(&group[..digits]);
                    count += digits;
                    end += digits;
                    if digits != group.len() {
                        break;
                    }
                    end += 1;
                }
                if count >= 7 && groups.len() >= 3 {
                    for digits in groups {
                        let kind = if digits.starts_with('0') {
                            TokKind::Digits(digits.into())
                        } else {
                            TokKind::Number {
                                value: digits.parse().unwrap(),
                                suffix: None,
                            }
                        };
                        tokens.push(Tok {
                            kind,
                            pause_after: 0,
                        });
                    }
                    i = end.min(text.len());
                    continue;
                }
            }
            let version_context = tokens.last().is_some_and(|t| matches!(&t.kind,
                TokKind::Word(w) if matches!(w.to_ascii_lowercase().as_str(), "версия" | "версии" | "номер" | "version" | "build" | "сборка" | "ip" | "usb" | "file" | "test" | "android" | "windows" | "python" | "chrome")));
            let (kind, next) = parse_numeric_at(&text, i, version_context, true);
            tokens.push(Tok {
                kind,
                pause_after: 0,
            });
            i = next;
            continue;
        }
        if matches!(c, 'А'..='Я' | 'Ё') {
            tokens.push(Tok {
                kind: TokKind::Word(c.to_string()),
                pause_after: 0,
            });
            i += c.len_utf8();
            continue;
        }
        if is_cyrillic_letter(c) || c.is_ascii_alphabetic() {
            let start = i;
            let is_latin = c.is_ascii_alphabetic();
            i += c.len_utf8();
            while i < bytes.len() {
                let nc = text[i..].chars().next().unwrap();
                if is_latin && nc.is_ascii_alphabetic()
                    || !is_latin && (is_cyrillic_letter(nc) || nc == '\u{301}')
                {
                    i += nc.len_utf8();
                } else if !is_latin
                    && nc == '-'
                    && text[i + 1..]
                        .chars()
                        .next()
                        .map_or(false, is_cyrillic_letter)
                {
                    // Hyphenated compound word (e.g. Санкт-Петербург).
                    i += 1;
                    let hc = text[i..].chars().next().unwrap();
                    i += hc.len_utf8();
                } else if is_latin
                    && nc == '\''
                    && text[i + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                {
                    i += 1;
                } else if is_latin
                    && nc == '-'
                    && !matches!(bytes.get(i + 1..i + 3), Some([b'v' | b'V', b'0'..=b'9']))
                    && text[i + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                {
                    i += 1;
                } else {
                    break;
                }
            }
            let word = &text[start..i];
            tokens.push(Tok {
                kind: TokKind::Word(word.to_string()),
                pause_after: 0,
            });
            continue;
        }
        i += c.len_utf8();
        let before = text[..i - c.len_utf8()].chars().next_back();
        let after = text[i..].chars().next();
        match c {
            '+' => {
                tokens.push(Tok {
                    kind: TokKind::Word("плюс".into()),
                    pause_after: 0,
                });
            }
            '%' | '₽' | '$' | '€' | '£' | '¥' | '°' => {
                let number_start = i + text[i..].len()
                    - text[i..]
                        .trim_start_matches([' ', '\u{a0}', '\u{202f}'])
                        .len();
                if !matches!(c, '%' | '°')
                    && !before.is_some_and(|p| p.is_ascii_digit())
                    && text
                        .as_bytes()
                        .get(number_start)
                        .is_some_and(u8::is_ascii_digit)
                {
                    let (kind, next) = parse_numeric_at(&text, number_start, false, false);
                    tokens.push(Tok {
                        kind,
                        pause_after: 0,
                    });
                    i = next;
                }
                tokens.push(Tok {
                    kind: TokKind::Measure(c),
                    pause_after: 0,
                });
                if c == '°' {
                    let rest = text[i..].trim_start();
                    if let Some(unit) = rest
                        .chars()
                        .next()
                        .filter(|v| matches!(v, 'C' | 'c' | 'с' | 'С' | 'F' | 'f'))
                    {
                        let end = text.len() - rest.len() + unit.len_utf8();
                        if !text[end..].starts_with(char::is_alphabetic) {
                            let name = if matches!(unit, 'F' | 'f') {
                                "фаренге́йту"
                            } else {
                                "це́льсию"
                            };
                            for word in ["по", name] {
                                tokens.push(Tok {
                                    kind: TokKind::Word(word.into()),
                                    pause_after: 0,
                                });
                            }
                            i = end;
                        }
                    }
                }
            }
            '-' if before.is_some_and(char::is_whitespace)
                && matches!(
                    tokens.last().map(|t| &t.kind),
                    Some(TokKind::Number { .. } | TokKind::Decimal { .. } | TokKind::Digits(_))
                )
                && text[i..]
                    .trim_start()
                    .starts_with(|ch: char| ch.is_ascii_digit()) =>
            {
                tokens.push(Tok {
                    kind: TokKind::Word("минус".into()),
                    pause_after: 0,
                });
            }
            '-' | '−'
                if after.is_some_and(|n| n.is_ascii_digit())
                    && before
                        .map_or(true, |p| p.is_whitespace() || matches!(p, '(' | '=' | ':')) =>
            {
                tokens.push(Tok {
                    kind: TokKind::Word("минус".into()),
                    pause_after: 0,
                });
            }
            ':' if matches!(after, Some('\\' | '/')) => {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(200);
                }
            }
            // In Windows paths, a backslash delimits components. Explicit
            // character navigation still announces the full symbol name.
            '\\' if before.map_or(true, char::is_whitespace)
                && after.map_or(true, char::is_whitespace) =>
            {
                for word in crate::characters::character_name(c).split_whitespace() {
                    tokens.push(Tok {
                        kind: TokKind::Word(word.into()),
                        pause_after: 0,
                    });
                }
            }
            '\\' => {}
            '@' if before.is_some_and(char::is_alphanumeric)
                && after.is_some_and(char::is_alphanumeric) =>
            {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(140);
                }
                tokens.push(Tok {
                    kind: TokKind::Word("эт".into()),
                    pause_after: 260,
                });
            }
            '<' | '>' | '!' if after == Some('=') => {
                i += 1;
                let op = match c {
                    '<' => '≤',
                    '>' => '≥',
                    _ => '≠',
                };
                for word in crate::characters::character_name(op).split_whitespace() {
                    tokens.push(Tok {
                        kind: TokKind::Word(word.into()),
                        pause_after: 0,
                    });
                }
            }
            '@' | '&' | '=' | '№' | '≠' | '≤' | '≥' | '±' | '×' | '÷' | '−' | '§' | '‰' | '√'
            | '←' | '→' | '↑' | '↓' | '•' | '¢' | '`' | '∞' | '<' | '>' | '*' | '/' | '#' | '_'
            | '|' | '^' | '~' | '©' | '®' | '™' => {
                let left_number = matches!(
                    tokens.last().map(|t| &t.kind),
                    Some(TokKind::Number { .. } | TokKind::Decimal { .. } | TokKind::Digits(_))
                );
                let right_number = text[i..]
                    .trim_start()
                    .starts_with(|ch: char| ch.is_ascii_digit());
                let math = left_number && right_number;
                let name = match c {
                    '@' => "эт",
                    '&' => "энд",
                    '=' => "равно́",
                    '№' => "но́мер",
                    '#' => "решётка",
                    '<' => "ме́ньше чем",
                    '>' => "бо́льше чем",
                    '×' => "умно́жить на",
                    '*' if math => "умно́жить на",
                    '÷' => "раздели́ть на",
                    '/' if math => "раздели́ть на",
                    '^' if math => "в сте́пени",
                    _ => "",
                };
                let fallback;
                let name = if name.is_empty() {
                    fallback = crate::characters::character_name(c);
                    fallback.as_str()
                } else {
                    name
                };
                for word in name.split_whitespace() {
                    tokens.push(Tok {
                        kind: TokKind::Word(word.into()),
                        pause_after: 0,
                    });
                }
            }
            ',' | ';' | ':' => {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(140);
                }
            }
            '-' if before.is_some_and(char::is_alphabetic)
                && after.is_some_and(char::is_alphabetic) => {}
            '-' if before.is_some_and(char::is_alphabetic)
                && after.is_some_and(|c| c.is_ascii_digit()) =>
            {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(140);
                }
            }
            '—' | '–' | '-' => {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(260);
                }
            }
            '.' if before.is_some_and(char::is_alphanumeric)
                && after.is_some_and(|n| n.is_ascii_alphabetic()) =>
            {
                let suffix = text[i..]
                    .split(|c: char| !c.is_ascii_alphabetic())
                    .next()
                    .unwrap_or_default();
                // Scan each address once, even with many dotted labels.
                if i > address_end {
                    let delimiter =
                        |ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '<' | '>');
                    let start = text[..i].rfind(delimiter).unwrap_or(0);
                    address_end = i + text[i..].find(delimiter).unwrap_or(text.len() - i);
                    email = text[start..address_end].contains('@');
                }
                // The dot in a mail address is spoken. Common extensions
                // and domain labels get a single separating pause.
                let extension = !email
                    && ((suffix.len() <= 5 && spell_abbreviation(suffix, dict))
                        || matches!(
                            suffix.to_ascii_lowercase().as_str(),
                            "org"
                                | "com"
                                | "net"
                                | "ru"
                                | "io"
                                | "edu"
                                | "gov"
                                | "zip"
                                | "log"
                                | "ini"
                                | "exe"
                                | "pdf"
                                | "html"
                                | "json"
                                | "doc"
                                | "docx"
                                | "png"
                                | "jpg"
                                | "wav"
                                | "apk"
                        ));
                let gap = if email {
                    260
                } else if extension {
                    200
                } else {
                    140
                };
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(gap);
                }
                if extension {
                    continue;
                }
                tokens.push(Tok {
                    kind: TokKind::Word("точка".into()),
                    pause_after: gap,
                });
            }
            '…' => {
                if let Some(last) = tokens.last_mut() {
                    last.pause_after = last.pause_after.max(100);
                }
            }
            '.' | '!' | '?' => {
                if !tokens.is_empty() {
                    let question = c == '?';
                    let exclaim = c == '!';
                    let seg = build_segment(&mut tokens, dict, 650, question, exclaim);
                    if !seg.segment.items.is_empty() {
                        segments.push(seg);
                    }
                }
            }
            '\n' | '\r' => {
                if !tokens.is_empty() {
                    let seg = build_segment(&mut tokens, dict, 500, false, false);
                    if !seg.segment.items.is_empty() {
                        segments.push(seg);
                    }
                }
            }
            c if c.is_alphabetic() || matches!(c as u32, 0x1f000..=0x1faff | 0x2600..=0x27bf) => {
                for word in crate::characters::character_name(c).split_whitespace() {
                    tokens.push(Tok {
                        kind: TokKind::Word(word.into()),
                        pause_after: 0,
                    });
                }
            }
            _ => {}
        }
    }
    if !tokens.is_empty() {
        let seg = build_segment(&mut tokens, dict, 0, false, false);
        if !seg.segment.items.is_empty() {
            segments.push(seg);
        }
    }
    segments
}

#[test]
fn english_stress_points_to_a_full_vowel() {
    let dict = builtin_dictionary();
    for line in include_str!("../dicts/en_stress.tsv").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let (word, ordinal) = line.split_once('\t').unwrap();
        let ordinal = ordinal.parse::<usize>().unwrap() - 1;
        let entry = &dict.words[word];
        assert_eq!(entry.stress, Some(ordinal), "{word}");
        let vowel = entry
            .phones
            .as_ref()
            .unwrap()
            .iter()
            .filter_map(|s| s.chars().next())
            .filter(|&p| crate::selector::is_vowel_raw(p))
            .nth(ordinal);
        assert!(
            vowel.is_some_and(crate::selector::is_stressed_vowel_raw),
            "{word}: {vowel:?}"
        );
    }
}
