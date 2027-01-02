//! Zarya streaming Russian speech synthesis engine.
//!
//! Pipeline: text normalization / G2P -> per-phrase unit selection -> corpus
//! slice assembly (phase-aligned joins) -> word-level TD-PSOLA prosody ->
//! tone/gain -> chunked callback streaming with cancellation. Long texts can
//! also be synthesized sentence-parallel.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::g2p::{self, Dictionary};
use crate::psola::{self, JoinScratch, PsolaScratch};
use crate::selector::{self, SelectScratch};
use crate::style::{self, PresetTable, StyleConfig};
use crate::unitdb::UnitDb;

pub const SAMPLE_RATE: u32 = 22050;
const MAX_PHRASE_PHONES: usize = 96;

#[derive(Clone, Debug)]
pub struct SynthParams {
    pub voice: String,
    pub dict_path: Option<String>,
    /// Timbre preset/persona name; empty means neutral.  Takes precedence
    /// over `persona` when non-empty.
    pub preset: String,
    /// Alias for `preset`, used when `preset` is empty.
    pub persona: String,
    /// Explicit pitch offset in semitones added on top of `pitch` and the
    /// preset value; non-zero overrides the preset field unless masked off.
    pub pitch_semitones: f32,
    pub formant_scale: f32,
    pub eq_low_db: f32,
    pub eq_presence_db: f32,
    pub eq_high_db: f32,
    /// Breath noise in dB relative to voiced RMS; 0.0 disables.
    pub breath_db: f32,
    pub pause_scale: f32,
    /// Explicit style-field override bits (`style::FLAG_*`).
    pub style_mask: u32,
    pub rate: f32,
    pub pitch: f32,
    pub tone: f32,
    pub volume: f32,
    pub chunk_samples: usize,
    pub jobs: usize,
}

impl Default for SynthParams {
    fn default() -> Self {
        Self {
            voice: String::new(),
            dict_path: None,
            preset: String::new(),
            persona: String::new(),
            pitch_semitones: 0.0,
            formant_scale: 1.0,
            eq_low_db: 0.0,
            eq_presence_db: 0.0,
            eq_high_db: 0.0,
            breath_db: 0.0,
            pause_scale: 1.0,
            style_mask: 0,
            rate: 1.0,
            pitch: 1.0,
            tone: 0.0,
            volume: 1.0,
            chunk_samples: 512,
            jobs: 1,
        }
    }
}

impl SynthParams {
    pub fn low_latency() -> Self {
        let mut p = Self::default();
        p.chunk_samples = 256;
        p
    }
    fn normalized(&self) -> Self {
        fn finite_pos(v: f32, d: f32) -> f32 {
            if v.is_finite() && v > 0.0 {
                v
            } else {
                d
            }
        }
        let mut p = self.clone();
        p.rate = finite_pos(p.rate, 1.0).clamp(0.4, 4.0);
        p.pitch = finite_pos(p.pitch, 1.0).clamp(0.5, 2.0);
        p.tone = if p.tone.is_finite() {
            p.tone.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        p.volume = if p.volume.is_finite() {
            p.volume.clamp(0.0, 4.0)
        } else {
            1.0
        };
        p.chunk_samples = if p.chunk_samples == 0 {
            4096
        } else {
            p.chunk_samples.clamp(64, 65536)
        };
        p.jobs = p.jobs.max(1);
        p
    }
}

#[derive(Debug)]
pub enum SynthError {
    Cancelled,
    Io(String),
    Invalid(String),
    Synth(String),
}

impl std::fmt::Display for SynthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SynthError::Cancelled => write!(f, "cancelled"),
            SynthError::Io(s) => write!(f, "io error: {s}"),
            SynthError::Invalid(s) => write!(f, "invalid parameter: {s}"),
            SynthError::Synth(s) => write!(f, "synthesis error: {s}"),
        }
    }
}
impl std::error::Error for SynthError {}

pub struct VoicePack {
    pub dir: PathBuf,
    pub name: String,
    pub language: String,
    pub sample_rate: u32,
    pub version: String,
    pub presets: PresetTable,
    pub unitdb: UnitDb,
    samples: File,
    samples_offset: u64,
    samples_len: u64,
    output_gain: f32,
    character_gain: f32,
}

impl VoicePack {
    fn open(
        dir: &Path,
        samples: File,
        samples_offset: u64,
        samples_len: u64,
    ) -> Result<Self, SynthError> {
        let meta_path = dir.join("meta.tsv");
        let meta_text = std::fs::read_to_string(&meta_path)
            .map_err(|e| SynthError::Io(format!("read {}: {e}", meta_path.display())))?;
        let mut name = String::new();
        let mut language = "ru".to_string();
        let mut sample_rate = SAMPLE_RATE;
        let mut version = "0.1.0".to_string();
        let mut output_gain = None;
        let mut character_gain = None;
        for line in meta_text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.splitn(2, '\t');
            let k = it.next().unwrap_or("").trim();
            let v = it.next().unwrap_or("").trim();
            match k {
                "name" => name = v.to_string(),
                "language" => language = v.to_string(),
                "sample_rate" => {
                    sample_rate = v.parse::<u32>().map_err(|_| {
                        SynthError::Synth(format!("invalid sample_rate in meta.tsv: {v}"))
                    })?;
                }
                "version" => version = v.to_string(),
                "channels" if v != "1" => {
                    return Err(SynthError::Invalid("voice pack PCM must be mono".into()))
                }
                "sample_format" if !v.eq_ignore_ascii_case("s16le") => {
                    return Err(SynthError::Invalid("voice pack PCM must be S16LE".into()))
                }
                "character_gain" => {
                    let gain = v
                        .parse::<f32>()
                        .map_err(|_| SynthError::Invalid("invalid character_gain".into()))?;
                    if !gain.is_finite() || !(0.5..=2.0).contains(&gain) {
                        return Err(SynthError::Invalid(
                            "character_gain outside 0.5..2.0".into(),
                        ));
                    }
                    character_gain = Some(gain);
                }
                "output_gain" => {
                    let gain = v
                        .parse::<f32>()
                        .map_err(|_| SynthError::Invalid("invalid output_gain".into()))?;
                    if !gain.is_finite() || !(0.25..=4.0).contains(&gain) {
                        return Err(SynthError::Invalid("output_gain outside 0.25..4.0".into()));
                    }
                    output_gain = Some(gain);
                }
                _ => {}
            }
        }
        if name.is_empty() {
            name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("sonya")
                .to_string();
        }
        if sample_rate < 8000 || sample_rate > 96000 {
            return Err(SynthError::Synth(format!(
                "unsupported sample rate {sample_rate}"
            )));
        }
        let unitdb_path = dir.join("unitdb.dat");
        let unitdb = UnitDb::load(&unitdb_path).map_err(|e| SynthError::Io(e))?;
        let required = ((unitdb.max_end_ticks() * sample_rate as u64 + 5000) / 10000) * 2;
        if required > samples_len || samples_len < 2 {
            return Err(SynthError::Io(format!(
                "PCM range has {samples_len} bytes, unit database requires {required}"
            )));
        }
        let presets = PresetTable::load_pack(dir).map_err(SynthError::Synth)?;
        let output_gain = output_gain.unwrap_or(1.0);
        let character_gain = character_gain.unwrap_or(1.0);
        Ok(Self {
            dir: dir.to_path_buf(),
            name,
            language,
            sample_rate,
            version,
            presets,
            unitdb,
            samples,
            samples_offset,
            samples_len,
            output_gain,
            character_gain,
        })
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), SynthError> {
        #[cfg(unix)]
        use std::os::unix::fs::FileExt;
        #[cfg(windows)]
        use std::os::windows::fs::FileExt;
        if offset
            .checked_add(dst.len() as u64)
            .map_or(true, |end| end > self.samples_len)
        {
            return Err(SynthError::Io("corpus read past end of PCM range".into()));
        }
        let offset = self
            .samples_offset
            .checked_add(offset)
            .ok_or_else(|| SynthError::Invalid("PCM byte offset overflow".into()))?;
        offset
            .checked_add(dst.len() as u64)
            .ok_or_else(|| SynthError::Invalid("PCM byte range overflow".into()))?;
        let mut done = 0usize;
        while done < dst.len() {
            #[cfg(unix)]
            let read = self.samples.read_at(&mut dst[done..], offset + done as u64);
            #[cfg(windows)]
            let read = self
                .samples
                .seek_read(&mut dst[done..], offset + done as u64);
            let n = match read {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => result.map_err(|e| SynthError::Io(format!("corpus read: {e}")))?,
            };
            if n == 0 {
                return Err(SynthError::Io("corpus read past end of samples.pcm".into()));
            }
            done += n;
        }
        Ok(())
    }

    fn fill_unit(
        &self,
        cid: u32,
        pcm: &mut Vec<i16>,
        bytes: &mut Vec<u8>,
    ) -> Result<(), SynthError> {
        let rec = self.unitdb.rec(cid);
        self.fill_range(rec.start, rec.start + rec.dur, pcm, bytes)
    }

    // Read through a rounded boundary exactly once. Starting at the
    // unit's own label would drop or repeat up to seven samples at 22 kHz.
    fn fill_after(
        &self,
        cid: u32,
        previous_end: Option<u32>,
        pcm: &mut Vec<i16>,
        bytes: &mut Vec<u8>,
    ) -> Result<bool, SynthError> {
        let rec = self.unitdb.rec(cid);
        let cut = previous_end.filter(|_| rec.follows(previous_end));
        self.fill_range(cut.unwrap_or(rec.start), rec.start + rec.dur, pcm, bytes)?;
        Ok(cut.is_some())
    }

    fn sample_at(&self, tick: u32) -> u64 {
        (u64::from(tick) * u64::from(self.sample_rate) + 5000) / 10000
    }

    fn fill_range(
        &self,
        start: u32,
        end: u32,
        pcm: &mut Vec<i16>,
        bytes: &mut Vec<u8>,
    ) -> Result<(), SynthError> {
        let s0 = self.sample_at(start);
        let s1 = self.sample_at(end);
        let n = s1.saturating_sub(s0) as usize;
        pcm.clear();
        pcm.resize(n, 0);
        if n == 0 {
            return Ok(());
        }
        let nb = n * 2;
        bytes.resize(nb, 0);
        self.read_at(s0 * 2, &mut bytes[..nb])?;
        for i in 0..n {
            pcm[i] = i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
        }
        Ok(())
    }
}

pub struct SynthEngine {
    pub pack: VoicePack,
    dict: Dictionary,
}

impl SynthEngine {
    pub fn open(pack_dir: &Path) -> Result<Self, SynthError> {
        let samples_path = pack_dir.join("samples.pcm");
        let samples = File::open(&samples_path)
            .map_err(|e| SynthError::Io(format!("open {}: {e}", samples_path.display())))?;
        Self::open_with_samples(pack_dir, samples, 0)
    }

    /// Open a PCM stream embedded at a byte offset inside an existing file.
    pub fn open_with_samples(
        pack_dir: &Path,
        samples: File,
        offset: u64,
    ) -> Result<Self, SynthError> {
        let len = samples
            .metadata()
            .map_err(|e| SynthError::Io(format!("corpus metadata: {e}")))?
            .len();
        if offset > len {
            return Err(SynthError::Invalid("PCM offset past end of file".into()));
        }
        // An offset-only caller may be reading inside a larger container
        // whose trailing bytes need not be sample-aligned.
        Self::open_with_sample_range(pack_dir, samples, offset, (len - offset) & !1)
    }

    /// Open an embedded PCM stream with explicit byte bounds (e.g. ZIP/APK).
    pub fn open_with_sample_range(
        pack_dir: &Path,
        samples: File,
        offset: u64,
        length: u64,
    ) -> Result<Self, SynthError> {
        let file_len = samples
            .metadata()
            .map_err(|e| SynthError::Io(format!("corpus metadata: {e}")))?
            .len();
        if offset
            .checked_add(length)
            .map_or(true, |end| end > file_len)
            || length % 2 != 0
        {
            return Err(SynthError::Invalid("invalid PCM byte range".into()));
        }
        let pack = VoicePack::open(pack_dir, samples, offset, length)?;
        let mut dict = g2p::builtin_dictionary();
        dict.merge_pack_stress(pack_dir)
            .map_err(SynthError::Synth)?;
        if let Ok(dir) = std::env::var("ZARYA_DICT_DIR") {
            if !dir.is_empty() {
                let p = PathBuf::from(&dir);
                dict.load_file(&p).map_err(SynthError::Synth)?;
            }
        }
        Ok(Self { pack, dict })
    }

    pub fn open_default() -> Result<Self, SynthError> {
        let candidates: Vec<PathBuf> = if let Ok(v) = std::env::var("ZARYA_VOICE_DIR") {
            vec![PathBuf::from(v)]
        } else if let Ok(v) = std::env::var("VOICEGO_VOICES_DIR") {
            vec![
                PathBuf::from(&v).join("zarya"),
                PathBuf::from(&v).join("sonya"),
            ]
        } else {
            let xdg = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| {
                format!(
                    "{}/.local/share",
                    std::env::var("HOME").unwrap_or_else(|_| ".".into())
                )
            });
            vec![
                PathBuf::from(&xdg).join("voicego/voices/zarya"),
                PathBuf::from("voices/sonya"),
                PathBuf::from("sonya_pack"),
            ]
        };
        for c in candidates {
            if c.join("meta.tsv").is_file() {
                return Self::open(&c);
            }
        }
        Err(SynthError::Io(
            "no Zarya voice pack found (set ZARYA_VOICE_DIR)".into(),
        ))
    }

    pub fn voice_name(&self) -> &str {
        &self.pack.name
    }
    pub fn sample_rate(&self) -> u32 {
        self.pack.sample_rate
    }
    pub fn version(&self) -> &str {
        &self.pack.version
    }

    pub fn presets(&self) -> &PresetTable {
        &self.pack.presets
    }

    /// Canonical preset names: built-ins in fixed order, then pack additions.
    pub fn preset_names(&self) -> Vec<String> {
        self.pack.presets.names()
    }

    /// Resolve a preset name plus explicit style overrides into a clamped
    /// DSP configuration.  Invalid preset names fail listing available ones.
    pub fn resolve_style(&self, params: &SynthParams) -> Result<StyleConfig, SynthError> {
        let preset_name = if !params.preset.trim().is_empty() {
            params.preset.trim()
        } else {
            params.persona.trim()
        };
        let mut style = if preset_name.is_empty() {
            StyleConfig::default()
        } else {
            self.pack
                .presets
                .resolve(preset_name)
                .map_err(SynthError::Invalid)?
        };
        let mask = params.style_mask;
        if mask & style::FLAG_FORMANT_SET != 0
            || (params.formant_scale.is_finite() && (params.formant_scale - 1.0).abs() > 1e-6)
        {
            style.formant_scale = if params.formant_scale.is_finite() && params.formant_scale > 0.0
            {
                params.formant_scale
            } else {
                1.0
            };
        }
        if mask & style::FLAG_EQ_LOW_SET != 0
            || (params.eq_low_db.is_finite() && params.eq_low_db.abs() > 1e-6)
        {
            style.eq_low_db = if params.eq_low_db.is_finite() {
                params.eq_low_db
            } else {
                0.0
            };
        }
        if mask & style::FLAG_EQ_PRESENCE_SET != 0
            || (params.eq_presence_db.is_finite() && params.eq_presence_db.abs() > 1e-6)
        {
            style.eq_presence_db = if params.eq_presence_db.is_finite() {
                params.eq_presence_db
            } else {
                0.0
            };
        }
        if mask & style::FLAG_EQ_HIGH_SET != 0
            || (params.eq_high_db.is_finite() && params.eq_high_db.abs() > 1e-6)
        {
            style.eq_high_db = if params.eq_high_db.is_finite() {
                params.eq_high_db
            } else {
                0.0
            };
        }
        if mask & style::FLAG_BREATH_SET != 0
            || (params.breath_db.is_finite() && params.breath_db.abs() > 1e-6)
        {
            style.breath_db = if params.breath_db.is_finite() {
                if params.breath_db >= 0.0 {
                    0.0
                } else {
                    params.breath_db
                }
            } else {
                0.0
            };
        }
        if mask & style::FLAG_PAUSE_SET != 0
            || (params.pause_scale.is_finite() && (params.pause_scale - 1.0).abs() > 1e-6)
        {
            style.pause_scale = if params.pause_scale.is_finite() && params.pause_scale > 0.0 {
                params.pause_scale
            } else {
                1.0
            };
        }
        if mask & style::FLAG_PITCH_SEMITONES_SET != 0
            || (params.pitch_semitones.is_finite() && params.pitch_semitones.abs() > 1e-6)
        {
            style.pitch_semitones = if params.pitch_semitones.is_finite() {
                params.pitch_semitones
            } else {
                0.0
            };
        }
        Ok(style.clamped())
    }

    fn load_optional_dict(&self, params: &SynthParams) -> Result<Option<Dictionary>, SynthError> {
        let Some(dp) = params.dict_path.as_deref() else {
            return Ok(None);
        };
        if dp.is_empty() {
            return Ok(None);
        }
        let mut d = self.dict.clone();
        d.load_file(Path::new(dp)).map_err(SynthError::Synth)?;
        d.rebuild_stress_model();
        Ok(Some(d))
    }

    /// Synthesize with a streaming PCM callback. Callback returns false to
    /// cancel; a concurrent cancellation flag (`cancel`) is checked frequently.
    pub fn synthesize_with<F>(
        &self,
        text: &str,
        params: &SynthParams,
        cancel: Option<&AtomicBool>,
        mut cb: F,
    ) -> Result<(), SynthError>
    where
        F: FnMut(&[i16]) -> bool,
    {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(SynthError::Cancelled);
        }
        let params = params.normalized();
        let style = self.resolve_style(&params)?;
        let owned = self.load_optional_dict(&params)?;
        let dict: &Dictionary = owned.as_ref().unwrap_or(&self.dict);
        let phrases = parse_phrases(text, dict);
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(SynthError::Cancelled);
        }
        if phrases.is_empty() {
            return Ok(());
        }
        let mut sc = Scratch::default();
        let mut sink = Sink::new(params.chunk_samples, self.pack.sample_rate, cancel, &mut cb);
        self.run_phrases(&phrases, &params, &style, &mut sc, &mut sink)?;
        sink.finish()
    }

    pub fn synthesize_vec(&self, text: &str, params: &SynthParams) -> Result<Vec<i16>, SynthError> {
        let mut out = Vec::new();
        self.synthesize_with(text, params, None, |chunk| {
            out.extend_from_slice(chunk);
            true
        })?;
        Ok(out)
    }

    pub fn synthesize_parallel(
        &self,
        text: &str,
        params: &SynthParams,
    ) -> Result<Vec<i16>, SynthError> {
        let params = params.normalized();
        if params.jobs <= 1 {
            return self.synthesize_vec(text, &params);
        }
        let style = self.resolve_style(&params)?;
        let owned = self.load_optional_dict(&params)?;
        let dict: &Dictionary = owned.as_ref().unwrap_or(&self.dict);
        let phrases = parse_phrases(text, dict);
        if phrases.is_empty() {
            return Ok(Vec::new());
        }
        let nseg = phrases.iter().map(|p| p.seg).max().unwrap_or(0) + 1;
        if nseg <= 1 {
            return self.synthesize_vec(text, &params);
        }
        let mut groups: Vec<Vec<usize>> = vec![Vec::new(); nseg];
        for (i, p) in phrases.iter().enumerate() {
            groups[p.seg].push(i);
        }
        let results: Vec<Mutex<Option<Result<(Vec<i16>, usize, usize), SynthError>>>> =
            (0..nseg).map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let jobs = params.jobs.min(nseg);
        std::thread::scope(|scope| {
            for _ in 0..jobs {
                scope.spawn(|| loop {
                    let si = next.fetch_add(1, Ordering::Relaxed);
                    if si >= nseg {
                        break;
                    }
                    if groups[si].is_empty() {
                        *results[si].lock().unwrap() = Some(Ok((Vec::new(), 0, 0)));
                        continue;
                    }
                    let sub: Vec<Phrase> = groups[si].iter().map(|&i| phrases[i].clone()).collect();
                    let mut sc = Scratch::default();
                    let mut seg_out: Vec<i16> = Vec::new();
                    let lead_len = scale_samples(
                        self.boundary_len(&sub[0], true),
                        sub[0].boundary_rate(params.rate),
                    );
                    let seg_res = {
                        let mut collect = |c: &[i16]| {
                            seg_out.extend_from_slice(c);
                            true
                        };
                        let mut sink = Sink::new(
                            params.chunk_samples.max(4096),
                            self.pack.sample_rate,
                            None,
                            &mut collect,
                        );
                        match self.run_phrases(&sub, &params, &style, &mut sc, &mut sink) {
                            Ok(trail_len) => sink.finish().map(|_| (seg_out, trail_len, lead_len)),
                            Err(e) => Err(e),
                        }
                    };
                    *results[si].lock().unwrap() = Some(seg_res);
                });
            }
        });
        let mut out = Vec::new();
        let mut segments: Vec<Option<(Vec<i16>, usize, usize)>> = Vec::with_capacity(nseg);
        for slot in &results {
            match slot.lock().unwrap().take() {
                Some(Ok(v)) => segments.push(Some(v)),
                Some(Err(e)) => return Err(e),
                None => segments.push(None),
            }
        }
        for i in 0..nseg {
            let (seg, trail_len, _lead_len) = segments[i].take().unwrap_or((Vec::new(), 0, 0));
            out.extend_from_slice(&seg);
            if i + 1 < nseg {
                let gap_samples = scaled_gap_samples(
                    phrases[*groups[i].last().unwrap()].segment_gap_ms as f64,
                    self.pack.sample_rate,
                    &params,
                    &style,
                );
                let next_lead = segments[i + 1].as_ref().map(|x| x.2).unwrap_or(0);
                let sil = gap_samples
                    .saturating_sub(trail_len)
                    .saturating_sub(next_lead);
                out.extend(std::iter::repeat(0i16).take(sil));
            }
        }
        Ok(out)
    }

    fn run_phrases<F>(
        &self,
        phrases: &[Phrase],
        params: &SynthParams,
        style: &StyleConfig,
        sc: &mut Scratch,
        sink: &mut Sink<'_, F>,
    ) -> Result<usize, SynthError>
    where
        F: FnMut(&[i16]) -> bool,
    {
        let mut last_trail = 0usize;
        let mut emit_lead = true;
        for (pi, ph) in phrases.iter().enumerate() {
            sink.check_cancel()?;
            let join_previous =
                pi > 0 && !phrases[pi - 1].is_seg_end && phrases[pi - 1].pause_ms.is_none();
            let trail_len =
                self.run_phrase(ph, params, style, sc, sink, emit_lead, join_previous)?;
            last_trail = trail_len;
            if pi + 1 < phrases.len() {
                let next = &phrases[pi + 1];
                let gap_ms = if ph.is_seg_end {
                    ph.segment_gap_ms
                } else {
                    ph.pause_ms.unwrap_or(0)
                };
                let gap = scaled_gap_samples(gap_ms as f64, self.pack.sample_rate, params, style);
                let remaining = gap.saturating_sub(trail_len);
                // Include the natural onset when the pause has room for it.
                // A short comma or a streaming split must not gain a full lead-in.
                let lead = if ph.is_seg_end || remaining > 0 {
                    scale_samples(
                        self.boundary_len(next, true),
                        next.boundary_rate(params.rate),
                    )
                } else {
                    0
                };
                emit_lead = ph.is_seg_end || (lead > 0 && remaining >= 4 * lead / 5);
                sink.push_silence(if emit_lead {
                    remaining.saturating_sub(lead)
                } else {
                    remaining
                })?;
            }
        }
        Ok(last_trail)
    }

    fn run_phrase<F>(
        &self,
        ph: &Phrase,
        params: &SynthParams,
        style: &StyleConfig,
        sc: &mut Scratch,
        sink: &mut Sink<'_, F>,
        emit_lead: bool,
        join_previous: bool,
    ) -> Result<usize, SynthError>
    where
        F: FnMut(&[i16]) -> bool,
    {
        let sr = self.pack.sample_rate;
        if ph.chars.is_empty() {
            return Ok(0);
        }
        let cancel = sink.cancel;
        let u = &self.pack.unitdb;
        let mut raw = Vec::with_capacity(ph.chars.len() + 2);
        raw.push(ph.left_context as u8);
        for &c in &ph.chars {
            raw.push(if c.is_ascii() { c as u8 } else { b'?' });
        }
        raw.push(ph.right_context as u8);
        let mut phrase = std::mem::take(&mut sc.group);
        phrase.clear();
        let mut spans: Vec<PhoneSpan> = Vec::with_capacity(ph.chars.len());
        let unbroken_end = |id| u.rec(id).unbroken_end();
        let guard = boundary_guard(sr);
        let mut previous_end = None;
        if emit_lead {
            if let Some(c) = cancel {
                if c.load(Ordering::Relaxed) {
                    sc.group = phrase;
                    return Err(SynthError::Cancelled);
                }
            }
            self.append_boundary(&raw, true, &mut phrase, sc)?;
            if ph.character_contour.is_none() {
                let trim = phrase.len().saturating_sub(guard);
                phrase.drain(..trim);
            }
            previous_end = self.boundary_cid(&raw, true).and_then(unbroken_end);
        }
        let mut trimmed_closure = 0;
        let letter = matches!(
            ph.character_contour,
            Some(
                CharacterContour::OpenLetter
                    | CharacterContour::HighLetter
                    | CharacterContour::LowLetter
            )
        );
        let n = ph.chars.len();
        let durations: Vec<f64> = raw
            .windows(3)
            .enumerate()
            .map(|(i, tri)| ph.duration(i, tri[0], tri[1], tri[2]))
            .collect();
        let recording = if ph.keep_padding() && u.join_tables().is_some() {
            crate::path_selection::recording(u, &raw, &durations, cancel)
        } else {
            None
        };
        // A whole name already contains the onset and release. Keep a
        // short guard either side and taper the actual voice, not only
        // the outermost samples of the surrounding pause.
        let fast_lead = (sr as f32 * 0.007 * (params.rate - 1.0).clamp(0.0, 0.5)) as usize;
        // Initial affricates and stops before a glide may only have a
        // usable release. A borrowed closure can bring in a previous vowel.
        let release = if recording.is_none()
            && letter
            && u.join_tables().is_some()
            && matches!((raw[1], raw[2]), (b'Q', b'A') | (b'k', b'j'))
        {
            crate::path_selection::initial_release(
                u,
                raw[1],
                raw[2],
                durations[0] as u32,
                &mut sc.right_ids,
            )
        } else {
            None
        };
        let natural = recording.is_some() || release.is_some();
        if natural {
            phrase.truncate(guard + fast_lead);
        }
        if let Some(cid) = release {
            self.pack
                .fill_unit(cid, &mut sc.unit_pcm, &mut sc.unit_bytes)?;
            let start = phrase.len();
            psola::fade_edges(&mut sc.unit_pcm, sr, true, false);
            phrase.extend_from_slice(&sc.unit_pcm);
            previous_end = unbroken_end(cid);
            spans.push(PhoneSpan {
                start,
                end: phrase.len(),
                stressed: false,
            });
        } else if let Some(record) = &recording {
            let origin = self.pack.sample_at(record.start);
            let end = record.ends[n - 1];
            self.pack
                .fill_range(record.start, end, &mut sc.unit_pcm, &mut sc.unit_bytes)?;
            psola::fade_edges(&mut sc.unit_pcm, sr, true, true);
            let start = phrase.len();
            psola::join_segment(&mut phrase, &sc.unit_pcm, sr, false, &mut sc.join);
            let base = phrase.len().saturating_sub(sc.unit_pcm.len());
            let mut cursor = start;
            for (&tick, &stressed) in record.ends.iter().zip(&ph.stress) {
                let end = cursor.max(base + (self.pack.sample_at(tick) - origin) as usize);
                spans.push(PhoneSpan {
                    start: cursor,
                    end,
                    stressed,
                });
                cursor = end;
            }
        }
        let sequence = if !natural
            && matches!(ph.character_contour, None | Some(CharacterContour::Other))
            && n >= 3
            && u.join_tables().is_some()
        {
            let prosody = ph.pitch_plan(&durations);
            crate::path_selection::select(u, &raw, &durations, &prosody, cancel)
        } else {
            None
        };
        for pi in spans.len()..n {
            if let Some(c) = cancel {
                if c.load(Ordering::Relaxed) {
                    sc.group = phrase;
                    return Err(SynthError::Cancelled);
                }
            }
            let ri = pi + 1;
            let cur = raw[ri];
            let left = raw[ri - 1];
            let right = raw[ri + 1];
            if sequence.is_none() {
                u.lookup_into(cur, left, right, true, &mut sc.left_ids);
                u.lookup_into(cur, left, right, false, &mut sc.right_ids);
            }
            let start = phrase.len();
            let cluster_release =
                if pi == 0 && left == b'#' && cur == b'k' && right == b'n' && sequence.is_some() {
                    crate::path_selection::initial_release(
                        u,
                        cur,
                        right,
                        durations[pi] as u32,
                        &mut sc.right_ids,
                    )
                } else {
                    None
                };
            if let Some(cid) = cluster_release {
                self.pack
                    .fill_unit(cid, &mut sc.unit_pcm, &mut sc.unit_bytes)?;
                psola::join_segment(&mut phrase, &sc.unit_pcm, sr, false, &mut sc.join);
                previous_end = unbroken_end(cid);
            } else if sequence.is_none() && (sc.left_ids.is_empty() || sc.right_ids.is_empty()) {
                let cands = if !sc.left_ids.is_empty() {
                    &sc.left_ids
                } else {
                    &sc.right_ids
                };
                if let Some(&cid) = cands.first() {
                    let connected = self.pack.fill_after(
                        cid,
                        previous_end,
                        &mut sc.unit_pcm,
                        &mut sc.unit_bytes,
                    )?;
                    psola::join_segment(&mut phrase, &sc.unit_pcm, sr, connected, &mut sc.join);
                    previous_end = unbroken_end(cid);
                } else if cur == b'?' {
                    // Some older voice packs omit the optional vowel-onset
                    // unit. The following vowel still has its own context.
                } else {
                    return Err(SynthError::Synth(format!(
                        "voice pack has no unit for phone {:?}",
                        cur as char
                    )));
                }
            } else {
                let tgt = durations[pi];
                let selected = if let Some(path) = &sequence {
                    Some(path[pi])
                } else {
                    sc.sel.preferred_start = previous_end;
                    // An unvoiced release can lead into a quiet vowel.
                    // Across a glide the sustained level still matters.
                    let after_release =
                        release.is_some() && pi == 1 && selector::is_vowel_raw(cur as char);
                    let held_sound = letter
                        && !after_release
                        && (selector::is_vowel_raw(cur as char)
                            || matches!(cur, b'm' | b'n' | b'l' | b'L' | b'j'));
                    let alternatives = selector::half_candidates(
                        u,
                        &sc.left_ids,
                        &sc.right_ids,
                        tgt,
                        if after_release { 0.01 } else { 0.06 },
                        0.55,
                        0.04,
                        if held_sound { 18 } else { 6 },
                        &mut sc.sel,
                    );
                    let mut selected = None;
                    let voiced_join = selector::is_voiced_raw(left as char)
                        && selector::is_voiced_raw(cur as char);
                    let tail = psola::EdgeFeatures::from_pcm(&phrase, sr, false);
                    for candidate in alternatives {
                        if let Some(c) = cancel {
                            if c.load(Ordering::Relaxed) {
                                sc.group = phrase;
                                return Err(SynthError::Cancelled);
                            }
                        }
                        let choice = candidate.choice;
                        let mut cost = candidate.cost;
                        self.pack
                            .fill_unit(choice.cid_l, &mut sc.unit_pcm, &mut sc.unit_bytes)?;
                        if held_sound {
                            cost += sustained_level_cost(&sc.unit_pcm);
                        }
                        if voiced_join && !u.rec(choice.cid_l).follows(previous_end) {
                            let head = psola::EdgeFeatures::from_pcm(&sc.unit_pcm, sr, true);
                            cost += 0.10 * tail.distance(head);
                        }
                        if !choice.paired || held_sound {
                            let left_edge = psola::EdgeFeatures::from_pcm(&sc.unit_pcm, sr, false);
                            self.pack.fill_unit(
                                choice.cid_r,
                                &mut sc.unit_pcm,
                                &mut sc.unit_bytes,
                            )?;
                            if held_sound {
                                cost += sustained_level_cost(&sc.unit_pcm);
                            }
                            if !choice.paired {
                                let right_edge =
                                    psola::EdgeFeatures::from_pcm(&sc.unit_pcm, sr, true);
                                cost += 0.18 * left_edge.distance(right_edge);
                            }
                        }
                        if selected.as_ref().map_or(true, |(best, _)| cost < *best) {
                            selected = Some((cost, choice));
                        }
                    }

                    selected.map(|(_, choice)| choice)
                };
                if let Some(choice) = selected {
                    let connected = self.pack.fill_after(
                        choice.cid_l,
                        previous_end,
                        &mut sc.unit_pcm,
                        &mut sc.unit_bytes,
                    )?;
                    // Some initial stops have only one available left half.
                    // Trim excess quiet closure but keep the release intact.
                    if pi == 0
                        && left == b'#'
                        && (letter || ph.character_contour.is_none())
                        && matches!(cur, b'P' | b'p' | b'K' | b'k' | b'T' | b't')
                    {
                        let excess = f64::from(choice.dur_l) + f64::from(choice.dur_r) - tgt;
                        if excess > 150.0 {
                            let release = sc
                                .unit_pcm
                                .iter()
                                .position(|x| x.unsigned_abs() > 900)
                                .unwrap_or(sc.unit_pcm.len());
                            trimmed_closure = ((excess * sr as f64 / 10000.0) as usize)
                                .min(release.saturating_sub(sr as usize / 200));
                        }
                    }
                    let skip = if pi == 0 { trimmed_closure } else { 0 };
                    // Only use recorded pitch at a voiced splice. A stop
                    // release can carry pitch labels from an adjacent vowel.
                    let hint = |a, b| Some([u.edges(a)?.pitch[1], u.edges(b)?.pitch[0]]);
                    let voiced = selector::is_voiced_raw(cur as char);
                    let across = if !connected
                        && voiced
                        && selector::is_voiced_raw(left as char)
                        && pi > 0
                    {
                        sequence
                            .as_ref()
                            .and_then(|path| hint(path[pi - 1].cid_r, choice.cid_l))
                    } else {
                        None
                    };
                    psola::join_with_pitch(
                        &mut phrase,
                        &sc.unit_pcm[skip..],
                        sr,
                        skip == 0 && connected,
                        across,
                        &mut sc.join,
                    );
                    let paired = self.pack.fill_after(
                        choice.cid_r,
                        unbroken_end(choice.cid_l),
                        &mut sc.unit_pcm,
                        &mut sc.unit_bytes,
                    )?;
                    let within = if !paired && voiced && sequence.is_some() {
                        hint(choice.cid_l, choice.cid_r)
                    } else {
                        None
                    };
                    psola::join_with_pitch(
                        &mut phrase,
                        &sc.unit_pcm,
                        sr,
                        paired,
                        within,
                        &mut sc.join,
                    );
                    previous_end = unbroken_end(choice.cid_r);
                }
            }
            let stressed = ph.stress[pi];
            spans.push(PhoneSpan {
                start,
                end: phrase.len(),
                stressed,
            });
        }
        let stop_onset = matches!(
            raw.get(1),
            Some(b'p' | b'P' | b't' | b'T' | b'k' | b'K' | b'Q' | b'c')
        );
        if !natural && stop_onset && ph.left_context == '#' && !spans.is_empty() && emit_lead {
            let start = spans[0].start;
            let onset = spans[0].end;
            let cut = stop_closure(&phrase[start..], onset - start, sr);
            if cut > 0 {
                phrase.drain(start..start + cut);
                spans[0].end -= cut;
                for span in &mut spans[1..] {
                    span.start -= cut;
                    span.end -= cut;
                }
                trimmed_closure += cut;
                psola::fade_edges(&mut phrase[start..], sr, true, false);
            }
        }
        let trail_start = phrase.len();
        if ph.is_seg_end || ph.pause_ms.is_some() {
            self.append_boundary(&raw, false, &mut phrase, sc)?;
            if natural || ph.character_contour.is_none() {
                phrase.truncate(trail_start + guard);
            }
        }
        let trail_len = phrase.len() - trail_start;
        let speech_start = spans.first().map(|s| s.start).unwrap_or(0);
        let speech_end = spans.last().map(|s| s.end).unwrap_or(phrase.len());
        // A final unvoiced consonant cannot carry the end of a pitch
        // movement. Finish the contour while there are still vocal cycles.
        let pitch_end = if ph.is_seg_end && ph.character_contour.is_none() {
            ph.chars
                .iter()
                .rposition(|&c| selector::is_voiced_raw(c))
                .map_or(speech_end, |i| spans[i].end)
        } else {
            speech_end
        };
        let speech_len = pitch_end.saturating_sub(speech_start).max(1);
        if std::env::var_os("ZARYA_DEBUG").is_some() {
            eprintln!(
                "phrase offset={} len={} speech={}..{} q={} spans={:?}",
                sink.total_emitted + sink.buf.len().saturating_sub(sink.emit_pos),
                phrase.len(),
                speech_start,
                speech_end,
                ph.question,
                spans
                    .iter()
                    .map(|s| (s.start, s.end, s.stressed))
                    .collect::<Vec<_>>()
            );
        }
        sc.group = phrase;
        // Persona formant warp runs pre-PSOLA (zero added stream lookahead).
        if (style.formant_scale - 1.0).abs() > 0.003 {
            style::formant_warp(&mut sc.group, sr, style.formant_scale);
            if let Some(c) = cancel {
                if c.load(Ordering::Relaxed) {
                    return Err(SynthError::Cancelled);
                }
            }
        }
        if std::env::var_os("ZARYA_NO_PSOLA").is_some() {
            sc.group_shape.clear();
            sc.group_shape.extend_from_slice(&sc.group);
        } else if sequence.is_some() || natural {
            psola::shift_pitch_into(
                &sc.group,
                sr,
                params.pitch * style.pitch_multiplier(),
                &mut sc.psola,
                &mut sc.group_shape,
            );
        } else {
            let pitch_mul = params.pitch * style.pitch_multiplier();
            psola::apply_pitch_contour_abs_into(
                &sc.group,
                sr,
                |t_sec, base_f0| {
                    let sample = t_sec * sr as f64;
                    pitch_target(
                        sample,
                        speech_start as f64,
                        speech_len as f64,
                        base_f0,
                        ph,
                        &spans,
                        pitch_mul,
                    )
                },
                &mut sc.psola,
                &mut sc.group_shape,
            );
        }
        // Avoid bringing a preceding voiced sound up to vowel level in a
        // short letter name. The vowel carries the accent, then releases.
        if !natural && letter && stop_onset {
            if let Some(vowel) = spans.last().filter(|s| s.stressed) {
                shape_letter(
                    &mut sc.group_shape,
                    speech_start,
                    vowel.start,
                    speech_end,
                    sr,
                );
            }
        }
        let mut rate = if natural {
            params.rate
        } else {
            ph.rate(params.rate)
        };
        let extension = if natural {
            0
        } else if ph.short_word.is_some() {
            short_word_extension(&ph.chars, &spans, sr, ph.long_onset)
        } else if ph.character_contour.is_some() {
            trimmed_closure
        } else {
            0
        };
        if extension > 0 {
            rate *= sc.group_shape.len() as f32 / (sc.group_shape.len() + extension) as f32;
        }
        if ph.keep_padding() && ((rate - params.rate).abs() > 0.001 || (rate - 1.0).abs() > 0.001) {
            psola::scale_character(
                &sc.group_shape,
                sr,
                rate,
                params.rate,
                speech_start..speech_end,
                &mut sc.group,
            );
            std::mem::swap(&mut sc.group, &mut sc.group_shape);
        } else if (rate - 1.0).abs() > 0.001 {
            psola::time_scale_into(&sc.group_shape, sr, rate, &mut sc.group);
            std::mem::swap(&mut sc.group, &mut sc.group_shape);
        }
        // Post-PSOLA persona chain: breath -> EQ -> tone/gain/soft limiter.
        if style.breath_db < -0.01 {
            style::mix_breath(&mut sc.group_shape, sr, style.breath_db, phrase_seed(ph));
        }
        style::apply_eq(&mut sc.group_shape, sr, style);
        let rms = || {
            let energy = sc
                .group_shape
                .iter()
                .map(|&s| f64::from(s).powi(2))
                .sum::<f64>();
            (energy / sc.group_shape.len().max(1) as f64).sqrt() as f32
        };
        let level_adjustment = if self.pack.name == "sonya" {
            // Calibrate against active speech, independently of padding,
            // user volume and any explicit output gain from the pack.
            let level = style::active_level(&sc.group_shape, sr).max(1.0);
            let trim = if ph.keep_padding() {
                style::isolated_gain(&sc.group_shape, level)
            } else {
                (4900.0 / level).powf(0.4).clamp(0.70, 1.1)
            };
            if ph.character_contour.is_some() {
                trim * self.pack.character_gain
            } else {
                trim
            }
        } else if natural && ph.character_contour.is_some() {
            self.pack.character_gain
        } else if let Some(kind) = ph.character_contour {
            let target = match kind {
                CharacterContour::OpenLetter | CharacterContour::HighLetter => 10500.0,
                CharacterContour::LowLetter => 7000.0,
                CharacterContour::Digit | CharacterContour::RisingDigit => 8500.0,
                CharacterContour::Other => 7000.0,
            };
            let nominal = self.pack.output_gain * self.pack.character_gain;
            self.pack.character_gain
                * (target / (rms() * nominal).max(1.0))
                    .powf(0.90)
                    .clamp(0.65, 3.5)
        } else {
            1.0
        };
        let gain = params.volume.max(1.0) * self.pack.output_gain * level_adjustment;
        if self.pack.name == "sonya" && params.tone == 0.0 {
            style::speech_output(&mut sc.group_shape, gain, sr);
        } else {
            style::apply_output_at_rate(&mut sc.group_shape, gain, params.tone, sr);
        }
        psola::smooth_impulses(&mut sc.group_shape);
        psola::fade_edges(
            &mut sc.group_shape,
            sr,
            !join_previous,
            ph.is_seg_end || ph.pause_ms.is_some(),
        );
        // Attenuate after peak control. Otherwise the limiter cancels
        // changes to the volume slider for loud speech and short letters.
        if params.volume < 1.0 {
            for sample in &mut sc.group_shape {
                *sample = (f32::from(*sample) * params.volume).round() as i16;
            }
        }
        if let Some(c) = cancel {
            if c.load(Ordering::Relaxed) {
                return Err(SynthError::Cancelled);
            }
        }
        sink.push_audio(&sc.group_shape, join_previous, &mut sc.join)?;
        Ok(scale_samples(trail_len, ph.boundary_rate(params.rate)))
    }

    fn boundary_cid(&self, raw: &[u8], at_start: bool) -> Option<u32> {
        let u = &self.pack.unitdb;
        let (left, right) = if at_start {
            (0, *raw.get(1)?)
        } else {
            (*raw.get(raw.len().checked_sub(2)?)?, 0)
        };
        // The right half of the initial pause and the left half of the
        // final pause are adjacent to speech. Older packs may omit one.
        [!at_start, at_start]
            .into_iter()
            .find_map(|left_half| u.lookup(b'#', left, right, left_half).first().copied())
    }

    fn boundary_len(&self, ph: &Phrase, at_start: bool) -> usize {
        if ph.chars.is_empty() {
            return 0;
        }
        let mut raw = Vec::with_capacity(ph.chars.len() + 2);
        raw.push(b'#');
        for &c in &ph.chars {
            raw.push(if c.is_ascii() { c as u8 } else { b'?' });
        }
        raw.push(b'#');
        let Some(cid) = self.boundary_cid(&raw, at_start) else {
            return 0;
        };
        let rec = self.pack.unitdb.rec(cid);
        let sr = self.pack.sample_rate as u64;
        let s0 = (rec.start as u64 * sr + 5000) / 10000;
        let s1 = ((rec.start as u64 + rec.dur as u64) * sr + 5000) / 10000;
        let n = s1.saturating_sub(s0) as usize;
        if ph.character_contour.is_none() {
            n.min(boundary_guard(self.pack.sample_rate))
        } else {
            n
        }
    }

    fn append_boundary(
        &self,
        raw: &[u8],
        at_start: bool,
        buf: &mut Vec<i16>,
        sc: &mut Scratch,
    ) -> Result<(), SynthError> {
        if let Some(cid) = self.boundary_cid(raw, at_start) {
            self.pack
                .fill_unit(cid, &mut sc.unit_pcm, &mut sc.unit_bytes)?;
            psola::join_segment(
                buf,
                &sc.unit_pcm,
                self.pack.sample_rate,
                false,
                &mut sc.join,
            );
        }
        Ok(())
    }
}

fn boundary_guard(sr: u32) -> usize {
    sr as usize * 134 / 1000
}

fn shape_letter(pcm: &mut [i16], start: usize, nucleus: usize, end: usize, sr: u32) {
    let ramp = (sr as usize * 18 / 1000).max(1);
    let vowel = end.saturating_sub(nucleus).max(1);
    let begin = nucleus.saturating_sub(ramp);
    for (i, sample) in pcm.iter_mut().enumerate().skip(start) {
        let position = i.saturating_sub(nucleus) as f32 / vowel as f32;
        let gain = if i < nucleus {
            let t = (i.saturating_sub(begin) as f32 / ramp as f32).min(1.0);
            0.48 + 0.52 * t * t * (3.0 - 2.0 * t)
        } else {
            let t = ((position - 0.32) / 0.68).clamp(0.0, 1.0);
            1.0 - 0.52 * t * t * (3.0 - 2.0 * t)
        };
        *sample = (f32::from(*sample) * gain).round() as i16;
    }
}

// A recording that begins partway through a stop can still contain the
// previous vowel. Find the quiet closure preceding the release, retaining
// a short lead-in. Never infer a cut from a lone transient or a rising edge.
fn stop_closure(samples: &[i16], onset_len: usize, sr: u32) -> usize {
    let frame = (sr as usize * 4 / 1000).max(1);
    if onset_len < frame * 6 {
        return 0;
    }
    // The release can straddle the join with the following vowel.
    let onset = &samples[..samples.len().min(onset_len + 4 * frame)];
    let energy = |block: &[i16]| {
        block.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / block.len() as f64
    };
    let head = energy(&onset[..2 * frame]);
    if head < 400.0 * 400.0 {
        return 0;
    }
    let mut low = None;
    for (i, chunk) in onset.chunks_exact(frame).enumerate().skip(2) {
        let level = energy(chunk);
        if i * frame < onset_len && level < (head * 0.06).min(320.0 * 320.0) {
            low = Some(i);
        } else if let Some(start) = low {
            if level > (head * 0.12).min(520.0 * 520.0) {
                return (start * frame).min(onset_len - 4 * frame);
            }
        }
    }
    0
}

#[derive(Clone, Debug)]
struct Phrase {
    chars: Vec<char>,
    ends: Vec<bool>,
    stress: Vec<bool>,
    lengthened: Vec<bool>,
    pause_ms: Option<u32>,
    is_seg_end: bool,
    question: bool,
    falling_question: bool,
    exclaim: bool,
    seg: usize,
    segment_gap_ms: u32,
    left_context: char,
    right_context: char,
    starts_word: bool,
    english: Vec<bool>,
    english_count: usize,
    character_contour: Option<CharacterContour>,
    short_word: Option<WordContour>,
    long_onset: bool,
    articulation: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WordContour {
    Low,
    FinalStress,
    InitialStress,
}

impl WordContour {
    fn for_word(phones: &[char], features: &[g2p::PhoneFeatures]) -> Option<Self> {
        let mut vowels = phones
            .iter()
            .enumerate()
            .filter(|&(_, &c)| selector::is_vowel_raw(c));
        let (_, &first) = vowels.next()?;
        let second = vowels.next();
        if vowels.next().is_some() {
            return None;
        }
        Some(if second.is_none() && matches!(first, 'o' | 'u' | 'a') {
            Self::Low
        } else if second.is_some_and(|(i, _)| features[i].stressed) {
            Self::FinalStress
        } else {
            Self::InitialStress
        })
    }
}

// In short utterances a clipped closure or a compressed consonant cluster
// is conspicuous. Use the actual joined spans, so units that already have
// enough time do not get stretched a second time.
fn short_word_extension(phones: &[char], spans: &[PhoneSpan], sr: u32, long_onset: bool) -> usize {
    let ms = |duration| sr as usize * duration / 1000;
    let mut extra = 0;
    for (i, &phone) in phones.iter().enumerate() {
        let final_phone = i + 1 == phones.len();
        let target = match phone {
            's' | 'C' if i == 0 && long_onset => 200,
            'S' if i == 0 && matches!(phones, ['S', 'a', 'k' | 't' | 'p']) => 180,
            'p' if final_phone && i > 0 && phones[i - 1] == 'J' => 120,
            't' if final_phone && i > 0 && phones[i - 1] == 'y' => 100,
            't' if final_phone && i > 0 && phones[i - 1] == 'I' => 150,
            'p' | 't' | 'k' if final_phone => 190,
            'r' | 'R' if final_phone => 100,
            's' if i == 0 && phones.get(1) == Some(&'l') => 100,
            's' | 'S' | 'f' | 'x'
                if i == 0 && phones.get(1).is_some_and(|&c| !selector::is_vowel_raw(c)) =>
            {
                130
            }
            'D' | 'B' if i == 0 => 130,
            'v' | 'V' if i > 0 && !final_phone => 65,
            _ if spans[i].stressed && matches!(phones.get(i + 1..), Some(['r' | 'R'])) => 120,
            _ => continue,
        };
        extra += ms(target).saturating_sub(spans[i].end.saturating_sub(spans[i].start));
    }
    extra.min(ms(130))
}

#[derive(Clone, Copy, Debug)]
enum CharacterContour {
    OpenLetter,
    HighLetter,
    LowLetter,
    Digit,
    RisingDigit,
    Other,
}

impl Phrase {
    // The nuclear pitch of a short label depends on the stressed
    // vowel and its release. A final stop leaves less voiced time for
    // the fall than a liquid or an additional unstressed syllable.
    fn nuclear_pitch(&self, accent: usize, vowels_after: usize, single_accent: bool) -> f32 {
        let nucleus = self.chars[accent];
        let tail = &self.chars[accent + 1..];
        if let Some(kind) = self.short_word {
            match (vowels_after, nucleus, tail) {
                (0, _, [.., 'R']) => return 157.0,
                (0, 'i', ['s', 'k']) => return 237.0,
                (0, 'a', ['k']) if kind == WordContour::Low => return 165.0,
                (0, 'u', ['T']) if self.chars.len() == 3 => return 246.0,
                (0, 'o', [.., 'r']) => return 254.0,
                (0, 'e', [.., 'Q']) => return 238.0,
                (0, _, _) if kind == WordContour::Low && self.chars.len() >= 4 => return 167.0,
                (0, _, _) if kind != WordContour::FinalStress => return 216.0,
                (0, 'a', []) => return 157.0,
                (1, 'e', ['m', '@']) => return 250.0,
                (1, _, ['Q', 't', _] | ['m', 'k', ..] | ['l', 'k', ..]) => return 272.0,
                (1, _, ['x', '@', _] | ['$', 's', 'k']) | (1, 'a', ['t', '@']) => return 169.0,
                _ => {}
            }
        }
        match vowels_after {
            0 if single_accent => 178.0,
            0 => 169.0,
            1 if nucleus == 'o' && matches!(tail, ['p', 'k' | 'K', ..]) => 179.0,
            1 if self.short_word == Some(WordContour::InitialStress) => 222.0,
            1 => 185.0,
            2 => 215.0,
            _ => 249.0,
        }
    }

    // The target drives the choice of recording. Its pitch movement within a
    // phone is retained, including the release of a stressed vowel.
    fn pitch_plan(&self, durations: &[f64]) -> Vec<crate::path_selection::Prosody> {
        let n = durations.len();
        let mut centers = Vec::with_capacity(n);
        let mut elapsed = 0.0;
        for &ticks in durations {
            centers.push((elapsed + ticks * 0.5) as f32);
            elapsed += ticks;
        }
        let last = self.stress.iter().rposition(|&s| s);
        let first = self.stress.iter().position(|&s| s);
        let accent = last.unwrap_or(n - 1);
        let vowels_after = self.chars[accent + 1..]
            .iter()
            .filter(|&&c| selector::is_vowel_raw(c))
            .count();
        let last_vowel = self.chars.iter().rposition(|&p| selector::is_vowel_raw(p));
        let english = self.english_count == n;
        let final_f0 = self.nuclear_pitch(accent, vowels_after, first == last);
        let last_word_start = self.ends[..n - 1]
            .iter()
            .rposition(|&end| end)
            .map_or(0, |i| i + 1);
        let wh_opening = self.starts_word
            && english
            && self.ends.get(2) == Some(&true)
            && matches!(
                self.chars.as_slice(),
                ['x', 'a', 'J', ..] | ['v', 'E', 'r', ..]
            );
        let plain_question = self.falling_question
            || (wh_opening
                && matches!(
                    &self.chars[last_word_start..],
                    ['j', 'U'] | [.., 'a', 'j', 'l']
                ));
        let mut out = Vec::with_capacity(n);
        for (i, &time) in centers.iter().enumerate() {
            // Distances are in milliseconds from the nuclear accent. Align
            // it with the vowel even if the word has a long consonant coda.
            let delta = (time - centers[accent]) * 0.1;
            let position = time / elapsed.max(1.0) as f32;
            let base = if english { 219.0 } else { 225.0 } - 13.0 * position;
            let mut height = base;
            if self.stress[i] {
                height += if first == Some(i) { 22.0 } else { 16.0 };
            }
            if self.short_word == Some(WordContour::FinalStress)
                && i < accent
                && self.chars.last() == Some(&'R')
            {
                height -= 12.0;
            }
            if self.is_seg_end && last.is_some() {
                if self.question && !plain_question {
                    let rise = ((delta + 145.0) / 145.0).clamp(0.0, 1.0);
                    let fall = if vowels_after == 0 {
                        0.0
                    } else if !english {
                        // Keep the rise across the following sonorant.
                        // With several unstressed vowels the fall spans them.
                        let release =
                            (centers[last_vowel.unwrap_or(accent)] - centers[accent]) * 0.1;
                        ((delta - 75.0) / (release - 75.0).max(85.0)).clamp(0.0, 1.0)
                    } else {
                        ((delta - 35.0) / 130.0).clamp(0.0, 1.0)
                    };
                    let peak = if vowels_after == 0 { 320.0 } else { 333.0 };
                    let pre = if i < accent { height + 9.0 } else { base };
                    let tail = if !english && vowels_after > 0 {
                        200.0
                    } else {
                        175.0
                    };
                    height = pre + (peak - pre) * rise + (tail - peak) * fall;
                } else {
                    let fall = ((delta + 160.0) / 160.0).clamp(0.0, 1.0);
                    let tail = (delta / (115.0 * vowels_after.max(1) as f32)).clamp(0.0, 1.0);
                    height += fall * (final_f0 - height);
                    height += tail * (166.0 - height);
                }
            }
            if self.question && wh_opening && i < 3 && last_word_start > 0 {
                height = if self.chars[0] == 'x' && i == 1 {
                    176.0
                } else {
                    198.0
                };
            }
            let final_word = self.is_seg_end && i >= last_word_start;
            out.push(crate::path_selection::Prosody {
                pitch: height,
                syllable: None,
                lengthened: self.lengthened[i],
                stressed: self.stress[i],
                final_word,
                final_syllable: final_word && last_vowel.is_some_and(|v| i >= v),
                rising: final_word && self.question && !plain_question,
                initial: if i == 0 {
                    self.starts_word
                } else {
                    self.ends[i - 1]
                },
                last: self.ends[i],
            });
        }
        crate::path_selection::label_syllables(
            &self.chars,
            &self.english,
            &mut out,
            self.left_context == '#',
            self.is_seg_end || self.pause_ms.is_some(),
        );
        out
    }

    // Isolated labels often have one or two vowels. The onset and
    // release account for much of the word, so adjust their targets
    // before unit selection, independently of connected speech.
    fn short_word_ticks(&self, target: f64, left: u8, cur: u8, right: u8) -> f64 {
        match (left, cur, right) {
            (b'#', b'd', b'V') => 1650.0,
            (b'#', b'D', b'i') => 1760.0,
            (b'S', b'R', b'i') => 870.0,
            (b'D', b'i', b's') => 620.0,
            (b'V', b'e', b'R') => 900.0,
            (b'k', b'L', b'U') => 430.0,
            (b'L', b'U', b'Q') => 945.0,
            (b'#', b'^', b't') if self.chars.get(2) == Some(&'V') => 600.0,
            (b'V', b'e', b't') => 1020.0,
            (b'#', b'R', b'e') => 530.0,
            (b'#', b'T', b'e') if self.chars.get(2) == Some(&'k') => 1000.0,
            (b'#', b'T', b'e') => 760.0,
            (b'T', b'e', b'm') => 630.0,
            (b'e', b'm', b'@') => 800.0,
            // A second syllable already gives the onset room. Stretching
            // it as for a monosyllable delays the following consonants.
            (b'#', b'S', b'a') if self.short_word == Some(WordContour::Low) => 1800.0,
            (b'#', b'V', b'i') if self.chars.get(2) == Some(&'t') => 460.0,
            (b'V', b'i', b't') => 720.0,
            (b'#', b'V', b'i') if self.chars.get(2..4) == Some(&['d', 'Z']) => 540.0,
            (b'V', b'i', b'd') if self.chars.get(3) == Some(&'Z') => 810.0,
            (b'Z', b'I', b't') => 510.0,
            (b'I', b't', b'#') => 1540.0,
            (b'p', b'o', b'Q') => 880.0,
            (b'o', b'Q', b't') => 1340.0,
            (b'Q', b't', b'@') => 820.0,
            (b'T', b'e', b'k') => 450.0,
            (b'k', b's', b't') => 1100.0,
            (b'R', b'e', b'Q') => 1120.0,
            (b'e', b'Q', b'#') => 1320.0,
            (b'M', b'$', b'N') => 730.0,
            (b'^', b't', b'V') => 1380.0,
            (b'o', b'L', b'#') => 590.0,
            (b'k', b'o', b't') => 910.0,
            (b'o', b't', b'#') if self.chars.len() == 3 => 2090.0,
            (b't', b'@', b'#') => 1400.0,
            (b'R', b'O', b't') => 1200.0,
            (b'k', b'L', b'Y') => 330.0,
            (b'Y', b'Q', b'i') => 1820.0,
            (b'y', b't', b'#') => 1020.0,
            (b'v', b'y', b'x') => 660.0,
            (b'y', b'x', b'@') => 1110.0,
            (b'r', b'@', b'T') => 760.0,
            (b'#', b'k', b'L') if self.chars.get(2) == Some(&'U') => 1000.0,
            (b'#', b's', b'l') => 1000.0,
            (b'#', b'^', b'k') => 570.0,
            (b'n', b'a', b'#') => 1450.0,
            (b'^', b'k', b'n') => 1200.0,
            (b'p', b'K', b'$') => 1100.0,
            (b'v', b'a', b'R') => 1250.0,
            (_, b'v', b'a') => 760.0,
            (b'@', b'T', b'#') => 1300.0,
            _ => target,
        }
    }

    fn duration(&self, pi: usize, left: u8, cur: u8, right: u8) -> f64 {
        let word_start = if pi == 0 {
            self.starts_word
        } else {
            self.ends[pi - 1]
        };
        let word_end = self.ends.get(pi).copied().unwrap_or(false);
        let mut tgt = selector::target_ticks_ctx(
            cur as char,
            left as char,
            right as char,
            word_start,
            word_end,
        );
        if selector::is_vowel_raw(cur as char)
            && selector::is_stressed_vowel_raw(cur as char)
            && !self.stress[pi]
        {
            tgt *= 0.84;
        }
        // After a consonant the glide in a letter name is a transition,
        // not a second sustained vowel. Select a long nucleus from the pack
        // instead of stretching a short /u/ and its preceding glide together.
        if matches!(self.character_contour, Some(CharacterContour::HighLetter)) {
            match (left, cur, right) {
                (b'k', b'j', b'U') => tgt = 200.0,
                (b'j', b'U', b'#') => tgt = 2200.0,
                _ => {}
            }
        }
        if matches!(
            self.character_contour,
            Some(
                CharacterContour::OpenLetter
                    | CharacterContour::HighLetter
                    | CharacterContour::LowLetter
            )
        ) {
            match (left, cur, right) {
                (b'#', b'Q', b'A') => tgt = 740.0,
                (b'Q', b'A', b'#') => tgt = 1580.0,
                (b'#', b'k', b'j') => tgt = 600.0,
                (b'p', b'E', b'#') => tgt = 2200.0,
                (b'#', b'i', b'#') => tgt = 1950.0,
                (b'#', b'j', b'e') => tgt = 1350.0,
                (b'#', b'E', b's') => tgt = 1750.0,
                (b'E', b's', b'#') => tgt = 2550.0,
                (b'#', b'E', b'l') | (b'E', b'l', b'#') => tgt = 1400.0,
                _ => {}
            }
        }
        if matches!(self.character_contour, Some(CharacterContour::Other)) {
            match (left, cur, right) {
                (b'#', b'z', b'V' | b'n') => tgt = 1170.0,
                (b'V', b'O', b'z') => tgt = 1000.0,
                (b'O', b'z', b'd') => tgt = 400.0,
                (b'Q', b'k', b'@') => tgt = 1010.0,
                (b'k', b'Q', b'$') => tgt = 1420.0,
                (b'$', b's', b'l') => tgt = 1280.0,
                (b'a', b'k', b'Q') => tgt = 350.0,
                (b'Q', b'$', b's') => tgt = 400.0,
                (b'z', b'n', b'a') => tgt = 490.0,
                (b's', b'l', b'a') => tgt = 320.0,
                _ => {}
            }
        }
        if self.character_contour.is_none() {
            tgt = selector::speech_ticks(
                tgt,
                left as char,
                cur as char,
                right as char,
                self.stress[pi],
            );
            // An early accented vowel carries the opening of the contour.
            if self.short_word.is_none() && self.english_count == 0 {
                // A fricative and the following diphthong both need room
                // at the beginning of a group. Keep the final /ju/ audible.
                if left == b'#' && cur == b'f' && right == b'a' {
                    tgt = tgt.max(1400.0);
                }
                if pi <= 1 && cur == b'a' && right == b'j' && self.stress[pi] {
                    tgt = tgt.max(1450.0);
                }
                if cur == b'U' && right == b'#' && self.stress[pi] {
                    tgt = tgt.max(1550.0);
                }
            }
            if pi <= 1 && self.starts_word && self.stress[pi] && right != b'#' {
                match cur {
                    b'o' => tgt = tgt.max(950.0),
                    b'y' => tgt = tgt.max(800.0),
                    _ => {}
                }
            }
            // After a long initial cluster, keep the first stressed vowel
            // compact and allow the unstressed -уй glide to release.
            if pi >= 2
                && self.chars.get(pi - 2..pi + 2) == Some(&['d', 'r', 'a', 's'])
                && self.stress[pi]
            {
                tgt = 865.0;
            }
            if self.chars[pi..] == ['s', 't', 'v', 'J', 'j'] {
                tgt = 1170.0;
            }
            if self.chars.get(pi..pi + 4) == Some(&['v', 'J', 'j', 'T']) && left == b't' {
                tgt = 230.0;
            }
            if cur == b'$' && left == b'T' && right == b'#' && pi >= 2 && self.chars[pi - 2] == 'j'
            {
                tgt = 1300.0;
            }
            // A reduced final vowel can stand for both vowels of
            // -ние or -ния. Leave time for the preceding nasal.
            if !self.english[pi]
                && cur == b'N'
                && right == b'$'
                && self.ends.get(pi + 1) == Some(&true)
            {
                tgt = if left == b'e' && pi + 2 < self.chars.len() {
                    670.0
                } else {
                    730.0
                };
            }
            if !self.english[pi] && cur == b'$' && word_end && matches!(left, b'N' | b'V') {
                tgt = match (right == b'#', self.lengthened[pi]) {
                    (true, true) => 1610.0,
                    (true, false) => 1250.0,
                    (false, true) => 810.0,
                    (false, false) => 575.0,
                };
            }
            if self.chars.get(pi + 1..pi + 3) == Some(&['N', '$']) && cur == b'e' {
                tgt = tgt.max(920.0);
            }
            // In a stop cluster, preserve the first closure and the
            // unstressed vowel released by the second consonant.
            if cur == b'k' && right == b'n' && word_start {
                tgt = if left == b'#' { 570.0 } else { 1030.0 };
            }
            if cur == b'o' && left == b'n' && right == b'p' && !word_end {
                tgt = 700.0;
            }
            if cur == b'p' && matches!(right, b'k' | b'K') && !word_end {
                tgt = if right == b'K' { 1220.0 } else { 1050.0 };
            }
            if matches!(cur, b'@' | b'$')
                && matches!(left, b'k' | b'K')
                && right == b'#'
                && pi >= 2
                && self.chars[pi - 2] == 'p'
            {
                tgt = 1560.0;
            }
            if cur == b'T' && right == b'#' && self.chars.len() > 4 {
                tgt = tgt.min(1450.0);
            }
            if pi + 3 == self.chars.len()
                && cur == b'n'
                && right == b'I'
                && self.chars[pi + 2] == '$'
            {
                tgt = tgt.max(1000.0);
            }
            if self.english[pi] && cur == b'j' && left == b'a' {
                tgt = tgt.min(390.0);
            }
            if self.english[pi] && cur == b'a' && right == b'j' {
                tgt = tgt.min(750.0);
            }
            if self.question && self.english[pi] {
                match (left, cur, right) {
                    (b'x', b'a', b'J') if pi == 1 => tgt = 600.0,
                    (b'v', b'E', b'r') if pi == 1 => tgt = 540.0,
                    (b'r', b'j', b'U') if pi + 2 == self.chars.len() => tgt = 310.0,
                    (b'r', b'j', b'U') => tgt = 870.0,
                    (b'd', b'E', b'j') => tgt = 1280.0,
                    (b'E', b'j', b'#') => tgt = 1120.0,
                    (b'E', b'j', b'm') => tgt = 680.0,
                    (b'u', b'j', b'U') => tgt = 240.0,
                    _ => {}
                }
            }
            if self.question && !self.falling_question && right == b'#' && !self.english[pi] {
                match (left, cur) {
                    (b'L', b'$') => tgt = 1830.0,
                    (b'C', b'O') => tgt = 930.0,
                    (b'e', b'C') => tgt = 1430.0,
                    _ => {}
                }
            }
            if self.short_word.is_some() {
                tgt = self.short_word_ticks(tgt, left, cur, right);
            }
            if pi == 0 && self.long_onset {
                tgt = tgt.max(1900.0);
            }
        }
        // One phone may represent two underlying letters. Ask for a
        // slightly longer unit without duplicating a burst or a vowel.
        if self.lengthened[pi] && !(pi == 0 && self.long_onset) {
            tgt *= if selector::is_vowel_raw(cur as char) {
                1.12
            } else {
                1.18
            };
        }
        if !selector::is_vowel_raw(cur as char) && (cur == left || cur == right) {
            tgt *= 0.68;
        }
        if right == b'#'
            && !self.stress[pi]
            && pi > 0
            && !self.stress[pi - 1]
            && selector::is_vowel_raw(left as char)
            && selector::is_vowel_raw(cur as char)
        {
            // A glide shares the final syllable. A full reduced vowel after
            // a high vowel still carries the release of the word.
            if matches!((left, cur), (b'I', b'$') | (b'H', b'J')) {
                tgt = tgt.max(1300.0);
            } else {
                tgt = tgt.min(550.0);
            }
        }
        tgt
    }

    fn keep_padding(&self) -> bool {
        self.character_contour.is_some() || self.short_word.is_some()
    }

    fn boundary_rate(&self, user_rate: f32) -> f32 {
        if self.keep_padding() {
            user_rate
        } else {
            self.rate(user_rate)
        }
    }

    fn rate(&self, user_rate: f32) -> f32 {
        let english_fraction = self.english_count as f32 / self.chars.len().max(1) as f32;
        // The accented English inventory uses shorter approximated phone
        // sequences. Give them a modest additional articulation time.
        let stretch = if self.question { 0.02 } else { 0.055 };
        (user_rate * self.articulation / (1.0 + stretch * english_fraction)).clamp(0.4, 4.0)
    }
}

#[derive(Clone, Copy)]
struct PhoneSpan {
    start: usize,
    end: usize,
    stressed: bool,
}

#[derive(Default)]
struct Scratch {
    unit_pcm: Vec<i16>,
    unit_bytes: Vec<u8>,
    group: Vec<i16>,
    group_shape: Vec<i16>,
    left_ids: Vec<u32>,
    right_ids: Vec<u32>,
    join: JoinScratch,
    psola: PsolaScratch,
    sel: SelectScratch,
}

struct Sink<'a, F: FnMut(&[i16]) -> bool> {
    buf: Vec<i16>,
    sr: u32,
    emit_pos: usize,
    chunk: usize,
    cancel: Option<&'a AtomicBool>,
    cb: &'a mut F,
    pub total_emitted: usize,
}

impl<'a, F: FnMut(&[i16]) -> bool> Sink<'a, F> {
    fn new(chunk: usize, sr: u32, cancel: Option<&'a AtomicBool>, cb: &'a mut F) -> Self {
        Self {
            buf: Vec::new(),
            sr,
            emit_pos: 0,
            chunk: chunk.max(64),
            cancel,
            cb,
            total_emitted: 0,
        }
    }
    #[inline]
    fn check_cancel(&self) -> Result<(), SynthError> {
        if let Some(c) = self.cancel {
            if c.load(Ordering::Relaxed) {
                return Err(SynthError::Cancelled);
            }
        }
        Ok(())
    }
    fn flush_ready(&mut self) -> Result<(), SynthError> {
        loop {
            self.check_cancel()?;
            let limit = self.buf.len().saturating_sub(psola::join_history(self.sr));
            if limit < self.emit_pos + self.chunk {
                break;
            }
            let end = self.emit_pos + self.chunk;
            if !(self.cb)(&self.buf[self.emit_pos..end]) {
                return Err(SynthError::Cancelled);
            }
            self.emit_pos = end;
            self.total_emitted += self.chunk;
        }
        if self.emit_pos > 16384 {
            self.buf.drain(..self.emit_pos);
            self.emit_pos = 0;
        }
        Ok(())
    }
    fn push_audio(
        &mut self,
        audio: &[i16],
        join_previous: bool,
        sc: &mut JoinScratch,
    ) -> Result<(), SynthError> {
        self.check_cancel()?;
        let sr = self.sr;
        if join_previous
            && self.buf.len().saturating_sub(self.emit_pos) >= (sr as usize / 500).max(8)
        {
            psola::join_segment(&mut self.buf, audio, sr, false, sc);
        } else if !audio.is_empty() {
            self.buf.extend_from_slice(audio);
        }
        self.flush_ready()
    }
    fn push_silence(&mut self, n: usize) -> Result<(), SynthError> {
        if n > 0 {
            self.buf.extend(std::iter::repeat(0i16).take(n));
        }
        self.flush_ready()
    }
    fn finish(&mut self) -> Result<(), SynthError> {
        while self.emit_pos < self.buf.len() {
            self.check_cancel()?;
            let n = (self.buf.len() - self.emit_pos).min(self.chunk);
            let end = self.emit_pos + n;
            if !(self.cb)(&self.buf[self.emit_pos..end]) {
                return Err(SynthError::Cancelled);
            }
            self.emit_pos = end;
            self.total_emitted += n;
        }
        self.buf.clear();
        self.emit_pos = 0;
        self.check_cancel()
    }
}

fn scaled_gap_samples(ms: f64, sr: u32, params: &SynthParams, style: &StyleConfig) -> usize {
    (ms * sr as f64 / 1000.0 * style.pause_scale as f64 / params.rate as f64).round() as usize
}

fn scale_samples(samples: usize, rate: f32) -> usize {
    (samples as f64 / rate as f64).round() as usize
}

// A weak half of a sustained sound makes an isolated letter fade out.
// Prefer usable level in both halves, with no reward for louder peaks.
fn sustained_level_cost(samples: &[i16]) -> f64 {
    let energy = samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
    let rms = (energy / samples.len().max(1) as f64).sqrt();
    0.40 * (4800.0 / rms.max(1.0)).ln().clamp(0.0, 1.5)
}

fn phrase_seed(ph: &Phrase) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &c in &ph.chars {
        h ^= c as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h ^= ph.seg as u32;
    h = h.wrapping_mul(0x0100_0193);
    h ^= ph.pause_ms.unwrap_or(0);
    h = h.wrapping_mul(0x0100_0193);
    h ^= (ph.question as u32) << 1 | (ph.exclaim as u32);
    h = h.wrapping_mul(0x0100_0193);
    if h == 0 {
        1
    } else {
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_releases_keep_the_recorded_transition_in_sonya() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK").map(std::path::PathBuf::from) else {
            return;
        };
        if dir.file_name().and_then(|n| n.to_str()) != Some("sonya") {
            return;
        }
        let engine = SynthEngine::open(&dir).unwrap();
        let db = &engine.pack.unitdb;
        let dict = g2p::builtin_dictionary();
        let path = |text| {
            let ph = &parse_phrases(text, &dict)[0];
            let mut raw = vec![b'#'];
            raw.extend(ph.chars.iter().map(|&c| c as u8));
            raw.push(b'#');
            let times: Vec<_> = raw
                .windows(3)
                .enumerate()
                .map(|(i, tri)| ph.duration(i, tri[0], tri[1], tri[2]))
                .collect();
            let plan = ph.pitch_plan(&times);
            crate::path_selection::select(db, &raw, &times, &plan, None).unwrap()
        };
        let linked = |a, b| db.rec(b).follows(db.rec(a).unbroken_end());
        for text in [
            "До свидания.",
            "Начало задания.",
            "Выполнение.",
            "Сохранить изменения.",
            "Открыть меню?",
            "Я позвоню?",
        ] {
            let units = path(text);
            let end = units.len() - 1;
            assert!(units[end].paired, "{text}");
            assert!(linked(units[end - 1].cid_r, units[end].cid_l), "{text}");
        }
        let intro = path("До свидания.");
        assert!(linked(intro[0].cid_r, intro[1].cid_l));
        assert!(intro[1].paired);
        assert!(linked(intro[1].cid_r, intro[2].cid_l));
        let contour = |text| {
            let units = path(text);
            let last = units.last().unwrap();
            let onset = db.rec(last.cid_l).rec10[5];
            let release = db.rec(last.cid_r).rec10[5];
            release.cmp(&onset)
        };
        assert!(contour("Открыть меню?").is_le());
        assert!(contour("Я позвоню?").is_gt());
    }

    #[test]
    fn a_rounded_cut_reads_the_original_pcm_once() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let engine = SynthEngine::open(Path::new(&dir)).unwrap();
        let pack = &engine.pack;
        let unit = (0..pack.unitdb.nrec as u32)
            .map(|id| pack.unitdb.rec(id))
            .find(|r| r.start > 100 && r.dur > 100)
            .unwrap();
        let mut expected = Vec::new();
        let mut bytes = Vec::new();
        let start = unit.start - 100;
        pack.fill_range(start, unit.start + unit.dur, &mut expected, &mut bytes)
            .unwrap();
        for offset in -3..=3 {
            let cut = unit.start.checked_add_signed(offset).unwrap();
            let mut audio = Vec::new();
            let mut next = Vec::new();
            pack.fill_range(start, cut, &mut audio, &mut bytes).unwrap();
            assert!(pack
                .fill_after(unit.cid, Some(cut), &mut next, &mut bytes)
                .unwrap());
            audio.extend(next);
            assert_eq!(audio, expected);
        }
    }

    #[test]
    fn russian_cluster_links_to_a_voiced_letter_only_without_a_break() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("Диск D", "DizgDi"),
            ("Вход V", "fxotVi"),
            ("Диск, D", "Disk"),
            ("Диск C", "DiskCi"),
        ] {
            let phrase = &parse_phrases(text, &dict)[0];
            assert_eq!(phrase.chars.iter().collect::<String>(), expected, "{text}");
        }
    }

    #[test]
    fn rising_questions_keep_the_nucleus_on_the_final_content_word() {
        let dict = g2p::builtin_dictionary();
        for (text, rising) in [
            ("How are you?", false),
            ("How are you today?", true),
            ("Where is the menu?", true),
            ("What is your name?", true),
        ] {
            let phrase = &parse_phrases(text, &dict)[0];
            let plan = phrase.pitch_plan(&vec![800.0; phrase.chars.len()]);
            let accent = plan.iter().rfind(|p| p.stressed).unwrap();
            assert_eq!(accent.rising, rising, "{text}");
            assert_eq!(accent.pitch > 300.0, rising, "{text}");
        }
        let phrase = &parse_phrases("Сколько времени?", &dict)[0];
        let plan = phrase.pitch_plan(&vec![750.0; phrase.chars.len()]);
        let accent = plan.iter().rposition(|p| p.stressed).unwrap();
        assert!(plan[accent + 1].pitch > 300.0);
        assert!(plan.last().unwrap().pitch < 230.0);
    }

    #[test]
    fn interrogative_at_the_end_changes_the_contour_without_losing_the_question() {
        let dict = g2p::builtin_dictionary();
        for (text, falling) in [
            ("Почему?", true),
            ("А почему́ же?", true),
            ("Вы кто?", true),
            ("Где же?", true),
            ("А когда?", true),
            ("Почему сейчас?", false),
            ("Что делать?", false),
            ("Сколько времени?", false),
            ("Подключить устройство?", false),
            ("Где, же?", false),
            ("Сколько 12?", false),
        ] {
            let parts = parse_phrases(text, &dict);
            let ph = parts.last().unwrap();
            assert!(ph.question, "{text}");
            assert_eq!(ph.falling_question, falling, "{text}");
            let plan = ph.pitch_plan(&vec![800.0; ph.chars.len()]);
            assert_eq!(plan.iter().any(|p| p.rising), !falling, "{text}");
        }
    }

    #[test]
    fn unstressed_particles_share_the_host_accent_only_in_connected_speech() {
        let mut dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("Где же?", "gDeZI"),
            ("Что ли?", "StoL$"),
            ("Можно ли?", "moZn@L$"),
            ("Вы бы", "vybI"),
            ("же", "ZE"),
            ("бы", "by"),
            ("ли", "Li"),
            ("Где, же?", "ZE"),
        ] {
            let parts = parse_phrases(text, &dict);
            let ph = parts.last().unwrap();
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
            assert_eq!(ph.stress.iter().filter(|&&s| s).count(), 1, "{text}");
            assert_eq!(ph.ends.iter().filter(|&&s| s).count(), 1, "{text}");
        }
        dict.insert_phones("же", &["Z", "E"]);
        let ph = &parse_phrases("Где же?", &dict)[0];
        assert_eq!(ph.chars.iter().collect::<String>(), "gDeZE");
        assert_eq!(ph.ends.iter().filter(|&&s| s).count(), 2);
    }

    #[test]
    fn english_initial_i_respects_the_host_pause_and_custom_pronunciation() {
        let mut dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("What is your name?", "vatys"),
            ("Where is my file?", "vEris"),
            ("Find it.", "fajntyt"),
            ("Click it.", "kLikit"),
            ("Get, it.", "it"),
            ("This is", "wisis"),
        ] {
            let parts = parse_phrases(text, &dict);
            let phones = parts.last().unwrap().chars.iter().collect::<String>();
            assert!(phones.starts_with(expected), "{text}: {phones}");
        }
        dict.insert_phones("is", &["i", "s", "a"]);
        let ph = &parse_phrases("What is?", &dict)[0];
        assert!(ph.chars.ends_with(&['i', 's', 'a']));
    }

    #[test]
    fn contracted_vowel_has_its_own_release_and_shortens_inside_a_phrase() {
        let dict = g2p::builtin_dictionary();
        let duration = |text| {
            let ph = &parse_phrases(text, &dict)[0];
            let end = ph.ends.iter().position(|&e| e).unwrap();
            assert_eq!(ph.chars[end], '$');
            let next = ph.chars.get(end + 1).copied().unwrap_or('#');
            ph.duration(end, b'N', b'$', next as u8)
        };
        assert!(duration("изменения") > duration("времени"));
        assert!(duration("изменения текста") < duration("изменения"));
        assert!(duration("времени мало") < duration("изменения текста"));
    }

    #[test]
    fn question_rise_begins_before_the_accent_and_releases_after_it() {
        let dict = g2p::builtin_dictionary();
        for text in [
            "Сохранить изменения?",
            "Открыть документ?",
            "Закрыть приложение?",
        ] {
            let phrase = &parse_phrases(text, &dict)[0];
            let plan = phrase.pitch_plan(&vec![700.0; phrase.chars.len()]);
            let peak = plan.iter().rposition(|p| p.stressed).unwrap();
            let before = phrase.chars[..peak]
                .iter()
                .rposition(|&c| selector::is_vowel_raw(c))
                .unwrap();
            assert!(plan[peak].rising);
            assert!(plan[before].pitch > 230.0, "{text}");
            assert!(plan[peak].pitch > plan[before].pitch + 25.0, "{text}");
            if let Some(after) = phrase
                .chars
                .iter()
                .rposition(|&c| selector::is_vowel_raw(c))
            {
                if after > peak {
                    assert!(plan[after].pitch < 220.0, "{text}");
                }
            }
        }
    }

    #[test]
    fn connected_russian_respects_pauses_and_keeps_parallel_tracks_aligned() {
        let mut dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("отменить действие", "^tM$NiDejstV$"),
            ("сохранить текст", "s@xr^NiTekst"),
            ("без сохранения", "B$s@xr^NeN$"),
            ("конец строки", "k^Netstr^Ki"),
            ("список команд", "sPis@k^mant"),
            ("код доступа", "kodostJp@"),
            ("без имени", "B$zyM$N$"),
            ("подключить устройство", "p@tkLYQiTYstrojstv@"),
            ("область уведомлений", "obl@CTYV$d^mLeN$j"),
            ("следующая вкладка", "CLedJYW$fklatk@"),
            ("с сообщением", "s^pWeN$m"),
            ("в файл", "fajl"),
        ] {
            let ph = &parse_phrases(text, &dict)[0];
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
            for track in [&ph.stress, &ph.ends, &ph.lengthened, &ph.english] {
                assert_eq!(track.len(), ph.chars.len());
            }
            assert_eq!(ph.ends.last(), Some(&true));
        }
        let split = parse_phrases("сохранить, текст", &dict);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].chars.last(), Some(&'T'));
        assert_eq!(split[1].chars.first(), Some(&'T'));
        let joined = &parse_phrases("сохранить текст", &dict)[0];
        let pos = joined.chars.iter().position(|&c| c == 'T').unwrap();
        assert!(joined.lengthened[pos] && joined.ends[pos - 1]);
        dict.insert_phones("текст", &["T", "e", "k", "s", "t"]);
        assert!(parse_phrases("сохранить текст", &dict)[0]
            .chars
            .windows(2)
            .any(|s| s == ['T', 'T']));
    }

    #[test]
    fn question_rise_only_separates_the_last_onset() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("подключить устройство", "p@tkLYQiTYstrojstv@"),
            ("подключить устройство?", "p@tkLYQiTJstrojstv@"),
            ("подключить устройство к сети?", "p@tkLYQiTYstrojstv@kCeT$"),
            ("пять окон", "PATOk@n"),
            ("пять окон?", "PATok@n"),
            ("открыть адрес сегодня?", "^tkryTAdR$sC$vodN$"),
            ("открыть адрес?", "^tkryTadR$s"),
            ("открыть это?", "^tkryTet@"),
            ("видеть экран", "ViD$T$kran"),
            ("под окном?", "p^d^knom"),
            ("под окном дома?", "p@d^knomdom@"),
            ("введите изменения", "V$DiT$zM$NeN$"),
            ("введите изменения?", "V$DiT$$zM$NeN$"),
        ] {
            let ph = &parse_phrases(text, &dict)[0];
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
        }
    }

    #[test]
    fn joined_vowels_keep_key_names_and_accented_onsets_distinct() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("папки и файлы", "papK$fajlI"),
            ("папки игр", "papKigr"),
            ("имя и фамилия", "iM$f^MiL$"),
            ("сеть и интернет", "CeT$ntIrnEt"),
            ("введите имя", "V$DiT$iM$"),
            ("нажмите и удерживайте", "n^ZMiT$JDerZIv@jT$"),
            ("нажмите в любом месте", "n^ZMiT$vLYbomMeCT$"),
            ("клавиша И", "klaV$SI?i"),
            ("нажмите И", "n^ZMiT$?i"),
            ("нажмите И чтобы продолжить", "n^ZMiT$?iStobIpr^dolZIT"),
            ("настройки интерфейса", "n^strojK$ntIrFejs@"),
            ("на компьютере", "n@k^mPjUtIR$"),
            ("интерактивный", "$ntIr^kTivnIj"),
            ("О", "o"),
        ] {
            let ph = &parse_phrases(text, &dict)[0];
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
            assert_eq!(ph.chars.len(), ph.stress.len());
        }
        let ph = &parse_phrases("найти и заменить", &dict)[0];
        let first = ph.chars.iter().position(|&p| p == 'i').unwrap();
        assert!(ph.stress[first] && ph.lengthened[first]);
    }

    #[test]
    fn dental_clusters_share_one_release() {
        let dict = g2p::builtin_dictionary();
        for (text, expected, stop) in [
            ("подтвердить", "p@tV$rDiT", 't'),
            ("подтверждение", "p@tV$rZDeN$", 't'),
            ("отдельно", "^DeLn@", 'D'),
            ("ответьте", "^tVeT$", 'T'),
            ("идти", "$Ti", 'T'),
            ("будьте", "buT$", 'T'),
        ] {
            let ph = &parse_phrases(text, &dict)[0];
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
            assert!(ph
                .chars
                .iter()
                .zip(&ph.lengthened)
                .any(|(&c, &long)| c == stop && long));
        }
    }

    #[test]
    fn prepositions_keep_voicing_before_sonorants() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("под руку", "p^drukJ"),
            ("под окном", "p@d^knom"),
            ("под столом", "p@tst^lom"),
            ("из меню", "$zM$NU"),
            ("об ошибке", "^b^SypK$"),
            ("обо мне", "^b@mNe"),
            ("О программе", "^pr^graM$"),
            ("в сообщении", "fs@^pWeN$"),
            ("при запуске", "pR$zapJsK$"),
            ("перед экраном", "P$R$dIkran@m"),
            ("над окном", "n@d^knom"),
            ("через минуту", "Q$R$zM$nutJ"),
        ] {
            let ph = &parse_phrases(text, &dict)[0];
            assert_eq!(ph.chars.iter().collect::<String>(), expected, "{text}");
        }
    }

    #[test]
    fn greeting_keeps_the_accent_on_a_and_a_reduced_vowel_after_soft_t() {
        let dict = g2p::builtin_dictionary();
        for text in ["Здравствуйте", "Здравствуйте, Анна.", "Здравствуйте!"]
        {
            let phrase = &parse_phrases(text, &dict)[0];
            assert_eq!(phrase.chars.iter().collect::<String>(), "zdrastvJjT$");
            assert!(phrase.stress[3]);
            assert!(!phrase.stress[7] && !phrase.stress[10]);
            assert!(phrase.duration(9, b'j', b'T', b'$') >= 1000.0);
            assert!(phrase.duration(10, b'T', b'$', b'#') >= 1100.0);
        }
    }

    #[test]
    fn ui_words_keep_the_release_and_do_not_stretch_medial_endings() {
        let dict = g2p::builtin_dictionary();
        let button = &parse_phrases("Кнопка", &dict)[0];
        assert!(button.duration(0, b'#', b'k', b'n') >= 500.0);
        assert!(button.duration(5, b'k', b'@', b'#') >= 1400.0);
        let solo = &parse_phrases("Выполнение", &dict)[0];
        let joined = &parse_phrases("Выполнение команды", &dict)[0];
        let i = solo.chars.len() - 1;
        assert!(joined.duration(0, b'#', b'v', b'I') >= 850.0);
        assert!(solo.duration(i, b'N', b'$', b'#') > joined.duration(i, b'N', b'$', b'k'));
    }

    #[test]
    fn key_names_join_russian_words_without_changing_isolated_letters() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("F12", "EvdV$nac@T"),
            ("Shift+F10", "SyftpLUsEvDeC$T"),
            ("F", "Ef"),
            ("Ctrl+O", "ElpLUsoJ"),
            ("Ctrl+W", "ElpLUzdabljU"),
            ("Ctrl+Q", "ElpLUskjU"),
            ("Ctrl+U", "ElpLUsjU"),
        ] {
            let phrases = parse_phrases(text, &dict);
            assert_eq!(
                phrases.last().unwrap().chars.iter().collect::<String>(),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn merged_vowels_and_geminates_keep_their_length_feature() {
        let dict = g2p::builtin_dictionary();
        for (text, expected) in [
            ("Выполнение команды", "$"),
            ("Время", ""),
            ("Сохранить изменения?", "$"),
            ("Программа", "m"),
            ("Кнопка", ""),
            ("Здравствуйте", ""),
            ("Задание выполнено", "$"),
        ] {
            let phrase = &parse_phrases(text, &dict)[0];
            let plan = phrase.pitch_plan(&vec![770.0; phrase.chars.len()]);
            let marked: String = phrase
                .chars
                .iter()
                .zip(plan)
                .filter_map(|(&c, p)| p.lengthened.then_some(c))
                .collect();
            assert_eq!(marked, expected, "{text}");
        }
    }

    #[test]
    fn the_final_syllable_before_a_comma_keeps_a_continuing_tone() {
        let dict = g2p::builtin_dictionary();
        let phrases = parse_phrases("Выберите устройство, выберите устройство.", &dict);
        let last = |ph: &Phrase| {
            let plan = ph.pitch_plan(&vec![700.0; ph.chars.len()]);
            plan.last().unwrap().pitch
        };
        assert_eq!(phrases.len(), 2);
        assert!(last(&phrases[0]) > last(&phrases[1]));
    }

    #[test]
    fn letter_glide_leaves_the_hold_to_the_vowel() {
        let dict = g2p::builtin_dictionary();
        for letter in ["Q", "q"] {
            let phrase = &parse_phrases(letter, &dict)[0];
            assert_eq!(phrase.chars, ['k', 'j', 'U']);
            let glide = phrase.duration(1, b'k', b'j', b'U');
            let nucleus = phrase.duration(2, b'j', b'U', b'#');
            assert!(glide <= 300.0 && nucleus >= 1800.0);
        }
    }

    #[test]
    fn stop_letter_accent_tracks_the_vowel() {
        let mut pcm = [1000; 128];
        shape_letter(&mut pcm, 10, 40, 120, 1000);
        assert_eq!(pcm[9], 1000);
        assert!(pcm[10] < 600);
        assert!(pcm[10..=40].windows(2).all(|p| p[0] <= p[1]));
        assert_eq!(pcm[40], 1000);
        assert!(pcm[40..].windows(2).all(|p| p[0] >= p[1]));
        assert!(pcm[120] < 600);
    }

    #[test]
    fn isolated_stops_keep_the_burst_and_drop_a_preceding_vowel() {
        let mut samples = [1600; 48];
        samples[12..32].fill(40);
        assert_eq!(stop_closure(&samples, 48, 1000), 28);
        assert_eq!(stop_closure(&samples, 32, 1000), 16);
        assert_eq!(stop_closure(&samples[..32], 32, 1000), 0);
        samples[..12].fill(40);
        assert_eq!(stop_closure(&samples, 48, 1000), 0);
        samples.fill(1600);
        assert_eq!(stop_closure(&samples, 48, 1000), 0);
    }

    #[test]
    fn terminal_accent_tracks_the_vowel_before_the_coda() {
        let dict = g2p::builtin_dictionary();
        let plan = |text| {
            let phrase = &parse_phrases(text, &dict)[0];
            phrase.pitch_plan(&vec![770.0; phrase.chars.len()])
        };
        let question = plan("Открыть документ?");
        let statement = plan("Открыть документ.");
        let nucleus = question.iter().rposition(|p| p.stressed).unwrap();
        assert!(nucleus + 1 < question.len());
        assert!(question[nucleus].rising && question[nucleus].final_syllable);
        assert!(!statement[nucleus].rising);
        assert!(question[nucleus].pitch > statement[nucleus].pitch * 1.5);
        assert!(!question[0].final_word);
        let post = plan("Вы готовы?");
        let nucleus = post.iter().rposition(|p| p.stressed).unwrap();
        assert!(post[nucleus].pitch > post.last().unwrap().pitch);
    }

    #[test]
    fn speech_stops_use_different_onset_and_final_times() {
        for phone in ['p', 'k', 't'] {
            let onset = selector::speech_ticks(700.0, '#', phone, 'a', false);
            let middle = selector::speech_ticks(700.0, 'a', phone, 'a', false);
            let end = selector::speech_ticks(1400.0, 'a', phone, '#', false);
            assert!(onset < middle && middle < end);
        }
    }

    #[test]
    fn standalone_words_use_their_own_accent_and_timing() {
        let dict = g2p::builtin_dictionary();
        let word = |text| parse_phrases(text, &dict)[0].short_word;
        assert!(matches!(word("Словарь."), Some(WordContour::FinalStress)));
        assert!(matches!(word("Кнопка"), Some(WordContour::InitialStress)));
        assert!(matches!(word("Звук"), Some(WordContour::Low)));
        for text in [
            "Открыть словарь",
            "Словарь?",
            "Словарь!",
            "T",
            "а",
            "Open",
            "Загрузка",
        ] {
            assert!(word(text).is_none(), "{text}");
        }
        let span = |end| PhoneSpan {
            start: 0,
            end,
            stressed: false,
        };
        assert_eq!(
            short_word_extension(&['k'], &[span(1400)], 10000, false),
            500
        );
        assert_eq!(short_word_extension(&['k'], &[span(2000)], 10000, false), 0);
        assert_eq!(
            short_word_extension(&['s'], &[span(1200)], 10000, true),
            800
        );
        assert!(parse_phrases("Ссылка", &dict)[0].long_onset);
        assert!(!parse_phrases("Сын", &dict)[0].long_onset);
    }

    #[test]
    fn short_labels_keep_the_fricative_and_the_stressed_vowel_distinct() {
        let dict = g2p::builtin_dictionary();
        let step = &parse_phrases("Шаг", &dict)[0];
        let theme = &parse_phrases("Тема", &dict)[0];
        let hat = &parse_phrases("Шапка", &dict)[0];
        let visible = &parse_phrases("Видно", &dict)[0];
        assert_eq!(hat.short_word_ticks(1100.0, b'#', b'S', b'a'), 1100.0);
        assert_eq!(visible.short_word_ticks(700.0, b'V', b'i', b'd'), 700.0);
        assert!(step.short_word_ticks(1100.0, b'#', b'S', b'a') > 1100.0);
        assert!(step.nuclear_pitch(1, 0, true) < 180.0);
        assert!(theme.nuclear_pitch(1, 1, true) > 240.0);
        let span = |end| PhoneSpan {
            start: 0,
            end,
            stressed: false,
        };
        for (onset, extra) in [(1200, 600), (1800, 0), (2000, 0)] {
            let spans = [span(onset), span(950), span(1900)];
            assert_eq!(
                short_word_extension(&step.chars, &spans, 10000, false),
                extra
            );
        }
    }

    #[test]
    fn phrase_edges_use_the_half_next_to_speech() {
        let Some(pack) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let engine = SynthEngine::open(Path::new(&pack)).unwrap();
        let u = &engine.pack.unitdb;
        let start = u.lookup(b'#', 0, b'a', false);
        let end = u.lookup(b'#', b'a', 0, true);
        assert_eq!(engine.boundary_cid(b"#a#", true), Some(start[0]));
        assert_eq!(engine.boundary_cid(b"#a#", false), Some(end[0]));
    }
}

fn pitch_target(
    sample: f64,
    speech_start: f64,
    speech_len: f64,
    base_f0: f32,
    ph: &Phrase,
    spans: &[PhoneSpan],
    pitch_mul: f32,
) -> f32 {
    let pos = ((sample - speech_start) / speech_len.max(1.0)).clamp(0.0, 1.0) as f32;
    fn contour(points: [f32; 8], pos: f32) -> f32 {
        let x = pos * 7.0;
        let lo = x.floor() as usize;
        let hi = (lo + 1).min(7);
        let frac = x - lo as f32;
        points[lo] * (1.0 - frac) + points[hi] * frac
    }
    let shape = if let Some(kind) = ph.character_contour {
        let letter_pos = if matches!(
            kind,
            CharacterContour::OpenLetter
                | CharacterContour::HighLetter
                | CharacterContour::LowLetter
        ) {
            let first = ph.chars.iter().position(|&c| selector::is_voiced_raw(c));
            let last = ph.chars.iter().rposition(|&c| selector::is_voiced_raw(c));
            match (first, last) {
                (Some(first), Some(last)) => {
                    let start = spans[first].start as f64;
                    let end = spans[last].end as f64;
                    ((sample - start) / (end - start).max(1.0)).clamp(0.0, 1.0) as f32
                }
                _ => pos,
            }
        } else {
            pos
        };
        match kind {
            CharacterContour::OpenLetter => {
                contour([0.88, 0.90, 0.91, 0.94, 1.02, 1.10, 1.21, 1.29], letter_pos)
            }
            CharacterContour::HighLetter => {
                contour([0.99, 1.00, 1.02, 1.06, 1.10, 1.17, 1.25, 1.33], letter_pos)
            }
            CharacterContour::LowLetter => {
                contour([0.89, 0.87, 0.84, 0.81, 0.79, 0.77, 0.76, 0.77], letter_pos)
            }
            CharacterContour::Digit => {
                contour([1.11, 1.07, 1.03, 1.01, 0.98, 0.96, 0.94, 0.92], pos)
            }
            CharacterContour::RisingDigit => {
                contour([0.88, 0.92, 0.96, 0.98, 0.99, 1.04, 1.08, 1.10], pos)
            }
            CharacterContour::Other => {
                contour([1.13, 1.12, 1.06, 1.02, 0.98, 0.92, 0.85, 0.80], pos)
            }
        }
    } else if let Some(word) = ph.short_word {
        // A short standalone word has no preceding phrase to carry its
        // initial rise. Place the fall within the voiced interval.
        let start = ph
            .chars
            .iter()
            .position(|&c| selector::is_voiced_raw(c))
            .map_or(speech_start, |i| spans[i].start as f64);
        let end = speech_start + speech_len;
        let t = ((sample - start) / (end - start).max(1.0)).clamp(0.0, 1.0) as f32;
        match word {
            WordContour::Low => contour([0.89, 0.86, 0.81, 0.77, 0.74, 0.73, 0.75, 0.77], t),
            WordContour::FinalStress => {
                contour([0.96, 0.96, 0.93, 0.88, 0.80, 0.73, 0.71, 0.74], t)
            }
            WordContour::InitialStress => {
                contour([1.02, 1.05, 1.06, 1.00, 0.90, 0.79, 0.74, 0.76], t)
            }
        }
    } else if ph.question {
        // The Russian question accent is carried by a stressed vowel.
        // After the accent, the contour returns toward the base pitch.
        let last_stress = spans
            .iter()
            .rposition(|sp| sp.stressed && sp.end > sp.start);
        let final_accent = last_stress
            .is_some_and(|i| !ph.chars[i + 1..].iter().any(|&c| selector::is_vowel_raw(c)));
        let accent = last_stress
            .map(|i| {
                let sp = &spans[i];
                ((0.5 * (sp.start + sp.end) as f64 - speech_start) / speech_len).clamp(0.0, 1.0)
                    as f32
            })
            .unwrap_or(0.8)
            .clamp(0.50, 0.82);
        // A short question often has only one stressed vowel. Leave room
        // for its falling tail rather than stretching the rise over the coda.
        let short = ph.chars.len() <= 10;
        let accent = if short { accent.min(0.58) } else { accent };
        let width = if short { 0.09 } else { 0.10 };
        let emphasis = (-0.5 * ((pos - accent) / width).powi(2)).exp();
        if ph.falling_question {
            contour([0.87, 0.84, 0.81, 0.79, 0.77, 0.76, 0.76, 0.75], pos)
        } else if ph.english_count == ph.chars.len() {
            // English questions carry a later accent and sustain the final rise.
            contour([0.96, 1.01, 1.04, 1.00, 0.99, 1.04, 1.12, 1.18], pos) + 0.36 * emphasis
        } else if final_accent
            && !(short
                && ph.ends.get(2) == Some(&true)
                && matches!(ph.chars.get(..3), Some(['k', 'a', 'k' | 'g'])))
        {
            // With no post-tonic syllable, the question can end at its peak.
            let onset = last_stress.map_or(0.7, |i| {
                ((spans[i].start as f64 - speech_start) / speech_len) as f32
            });
            let start = (onset - 0.08).clamp(0.32, 0.78);
            let t = ((pos - start) / (1.0 - start) * 1.35).clamp(0.0, 1.0);
            contour([0.99, 1.02, 1.02, 0.99, 0.98, 0.96, 1.0, 1.02], pos)
                + 0.62 * t * t * (3.0 - 2.0 * t)
        } else if short {
            contour([1.00, 1.03, 1.04, 1.05, 1.00, 0.91, 0.81, 0.74], pos) + 0.57 * emphasis
        } else {
            contour([1.01, 1.05, 1.02, 1.02, 1.02, 1.03, 0.94, 0.74], pos) + 0.54 * emphasis
        }
    } else if ph.exclaim {
        contour([1.10, 1.02, 0.97, 0.99, 0.96, 0.98, 0.83, 0.76], pos)
    } else if !ph.is_seg_end {
        contour([1.06, 1.10, 1.00, 1.03, 1.02, 1.00, 1.02, 0.83], pos)
    } else if ph.english_count == ph.chars.len() {
        contour([1.01, 1.05, 1.03, 1.00, 1.02, 1.10, 0.96, 0.77], pos)
    } else {
        contour([1.02, 1.06, 1.00, 1.01, 1.04, 0.95, 0.78, 0.71], pos)
    };
    let mut bump = 0.0f32;
    if ph.character_contour.is_none() {
        let weight = if ph.short_word.is_some() {
            0.027
        } else if ph.question {
            0.045
        } else {
            0.085 * (4.0 * (1.0 - pos)).min(1.0)
        };
        for sp in spans {
            if sp.stressed && sp.end > sp.start {
                let center = 0.5 * (sp.start + sp.end) as f64;
                let width = 0.65 * (sp.end - sp.start) as f64;
                let distance = ((sample - center) / width.max(1.0)) as f32;
                if distance.abs() < 3.0 {
                    bump = bump.max(weight * (-0.5 * distance * distance).exp());
                }
            }
        }
    }
    (base_f0 * (shape + bump) * pitch_mul).clamp(60.0, 500.0)
}

fn character_profile(symbol: Option<char>) -> (Option<CharacterContour>, f32) {
    let character_contour = symbol.map(|c| match c {
        '2' | '8' | '9' => CharacterContour::RisingDigit,
        '0'..='9' => CharacterContour::Digit,
        'л' | 'ч' | 'я' | 'т' => CharacterContour::LowLetter,
        'и' | 'у' | 'ф' | 'э' | 'b' | 'c' | 'd' | 'e' | 'f' | 'p' | 'q' | 't' | 'v' | 'x' => {
            CharacterContour::HighLetter
        }
        'a'..='u' | 'y' | 'а'..='и' | 'к' | 'м'..='с' | 'х' | 'ц' | 'ш' | 'щ' | 'ю' | 'ё' => {
            CharacterContour::OpenLetter
        }
        _ => CharacterContour::Other,
    });
    // Vowels spoken in isolation and consonant names have different hold
    // times. Keep the surrounding pauses on the user's unmodified rate.
    let articulation = match symbol {
        Some('ю' | 'u') => 0.62,
        Some('ж' | 'щ' | 'v' | 'r') => 0.74,
        Some('d' | 'y' | '0') => 0.78,
        Some(
            'б' | 'в' | 'е' | 'з' | 'ш' | 'й' | 'м' | 'с' | 'ъ' | 'a' | 'b' | 'c' | 'g' | 'j' | 'm'
            | 's' | 't' | 'w' | 'x' | '7' | '8' | '£' | '(' | '|',
        ) => 0.82,
        Some(
            'н' | 'n' | '3' | '4' | '6' | '9' | 'г' | 'д' | 'я' | 'ц' | 'l' | '1' | '2' | '!' | '%'
            | '=' | '\\' | '/' | '<' | '>' | '?' | '-' | ')' | ']' | '{' | '}' | '\'',
        ) => 0.94,
        Some('а' | 'о' | 'у' | 'э' | 'к' | 'л' | 'п' | 'e' | 'p') => 1.00,
        Some('и') => 1.02,
        Some('т' | '5') => 1.07,
        Some('q') => 1.08,
        Some('ч') => 1.12,
        Some('&' | ',' | ':' | '[' | '_' | '`') => 0.88,
        Some('@') => 1.09,
        Some(c) if c.is_ascii_alphanumeric() || matches!(c, 'а'..='я' | 'ё') => 0.88,
        _ => 1.0,
    };
    (character_contour, articulation)
}

fn parse_phrases(text: &str, dict: &Dictionary) -> Vec<Phrase> {
    let symbol = crate::characters::isolated_symbol(text).and_then(|c| c.to_lowercase().next());
    let segs = g2p::plan_segments(text, dict);
    let mut phrases: Vec<Phrase> = Vec::new();
    for plan in &segs {
        let seg = &plan.segment;
        let mut frags: Vec<(Vec<char>, Vec<bool>, Vec<g2p::PhoneFeatures>, Option<u32>)> =
            Vec::new();
        let mut cur_chars: Vec<char> = Vec::new();
        let mut cur_ends: Vec<bool> = Vec::new();
        let mut cur_features = Vec::new();
        for (item, &features) in seg.items.iter().zip(&plan.features) {
            match item {
                g2p::TargetItem::Phone(tp) => {
                    if tp.sym != "#" && !tp.sym.is_empty() {
                        if let Some(c) = tp.sym.chars().next() {
                            cur_chars.push(c);
                            cur_ends.push(tp.words_after && !features.attach_to_next);
                            cur_features.push(features);
                        }
                    }
                }
                g2p::TargetItem::PauseMs(ms) => {
                    if !cur_chars.is_empty() {
                        frags.push((
                            std::mem::take(&mut cur_chars),
                            std::mem::take(&mut cur_ends),
                            std::mem::take(&mut cur_features),
                            Some(*ms),
                        ));
                    } else if let Some(last) = frags.last_mut() {
                        last.3 = Some(last.3.unwrap_or(0).max(*ms));
                    }
                }
            }
        }
        if !cur_chars.is_empty() {
            frags.push((cur_chars, cur_ends, cur_features, None));
        }
        if frags.is_empty() {
            continue;
        }
        let nf = frags.len();
        let segment_index = phrases.last().map_or(0, |p| p.seg + 1);
        for (fi, (mut chars, mut ends, mut features, pause)) in frags.into_iter().enumerate() {
            // Apply the voicing rules before splitting long phrases.
            let mut run_start = 0;
            while run_start < chars.len() {
                let language = features[run_start].english;
                let run_end = (run_start + 1..chars.len())
                    .find(|&idx| features[idx].english != language)
                    .unwrap_or(chars.len());
                g2p::apply_word_voicing(
                    &mut chars[run_start..run_end],
                    &ends[run_start..run_end],
                    &features[run_start..run_end],
                );
                // Letter names participate in Russian voicing on both
                // sides of a language boundary, as in "F12" and "плюс B".
                if run_end < chars.len()
                    && if language {
                        features[run_end - 1].spelled.is_some()
                    } else {
                        features[run_end].spelled.is_some()
                    }
                {
                    let next = chars[run_end];
                    g2p::voice_before_initial(&mut chars[run_start..run_end], next);
                }
                run_start = run_end;
            }
            g2p::connect_words(&mut chars, &mut ends, &mut features);
            let mut start = 0;
            while start < chars.len() {
                let limit = (start + MAX_PHRASE_PHONES).min(chars.len());
                let end = if limit == chars.len() {
                    limit
                } else {
                    (start + MAX_PHRASE_PHONES / 2..limit)
                        .rev()
                        .find(|&i| ends[i])
                        .map_or(limit, |i| i + 1)
                };
                let at_boundary = end == chars.len();
                let is_last = fi + 1 == nf && at_boundary;
                let letter = features[start].spelled.filter(|&c| {
                    features[start..end].iter().all(|f| f.spelled == Some(c))
                        && !ends[start..end - 1].contains(&true)
                });
                let (character_contour, articulation) = character_profile(symbol.or(letter));
                // In a lexicalized initialism, the letter names share a beat.
                // Scale by its share of the phrase to preserve surrounding text.
                let initials = features[start..end].iter().filter(|f| f.initialism).count();
                let articulation =
                    articulation * (1.0 + 0.22 * initials as f32 / (end - start) as f32);
                let short_word = if character_contour.is_none()
                    && segs.len() == 1
                    && nf == 1
                    && !seg.question
                    && !seg.exclaim
                    && chars.len() <= 10
                    && ends.iter().filter(|&&b| b).count() == 1
                    && !features.iter().any(|f| f.english)
                    && text
                        .trim()
                        .trim_end_matches('.')
                        .chars()
                        .all(|c| matches!(c, 'А'..='я' | 'ё' | 'Ё' | '\u{301}'))
                {
                    WordContour::for_word(&chars, &features)
                } else {
                    None
                };
                phrases.push(Phrase {
                    chars: chars[start..end].to_vec(),
                    ends: ends[start..end].to_vec(),
                    stress: features[start..end].iter().map(|f| f.stressed).collect(),
                    lengthened: features[start..end].iter().map(|f| f.lengthened).collect(),
                    pause_ms: if at_boundary { pause } else { None },
                    is_seg_end: is_last,
                    question: seg.question && is_last,
                    falling_question: plan.falling_question && is_last,
                    exclaim: seg.exclaim && is_last,
                    seg: segment_index,
                    segment_gap_ms: seg.trailing_pause_ms,
                    left_context: if start > 0 { chars[start - 1] } else { '#' },
                    right_context: chars.get(end).copied().unwrap_or('#'),
                    starts_word: start == 0 || ends[start - 1],
                    english: features[start..end].iter().map(|f| f.english).collect(),
                    english_count: features[start..end].iter().filter(|f| f.english).count(),
                    character_contour,
                    short_word,
                    long_onset: short_word.is_some()
                        && text
                            .trim_start()
                            .chars()
                            .take(2)
                            .filter(|c| matches!(c, 'с' | 'С'))
                            .count()
                            == 2,
                    articulation,
                });
                start = end;
            }
        }
    }
    phrases
}

/// Diagnostic representation of the actual synthesis phrases, including
/// the same bounded fragments and intonation flags used by the renderer.
pub fn dump_plan(text: &str, dict: &Dictionary) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for ph in parse_phrases(text, dict) {
        let raw: String = ph.chars.iter().collect();
        let bits: String = ph.ends.iter().map(|&b| if b { '1' } else { '0' }).collect();
        let _ = writeln!(
            out,
            "P\t{}\t{}\t{}\t{}\t{}",
            u8::from(ph.question),
            u8::from(ph.exclaim),
            ph.pause_ms.map_or(-1, i64::from),
            raw,
            bits
        );
    }
    out
}

pub fn print_phones(text: &str, dict: &Dictionary) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for (i, ph) in parse_phrases(text, dict).iter().enumerate() {
        if i == 0 || out.ends_with('\n') {
            let _ = write!(out, "{}: ", ph.seg);
        } else {
            out.push('|');
        }
        out.push('#');
        out.extend(&ph.chars);
        out.push('#');
        if ph.is_seg_end {
            if ph.question {
                out.push_str(" ?");
            }
            if ph.exclaim {
                out.push_str(" !");
            }
            out.push('\n');
        }
    }
    out
}
