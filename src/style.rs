//! Bounded persona/timbre DSP chain for Zarya.
//!
//! Presets are deterministic, bounded transformations applied on top of a
//! voice: formant warp (spectral-envelope frequency-axis warp), pitch offset,
//! three-band biquad EQ (low shelf, presence peak, high shelf), envelope-
//! shaped breath noise, pause scaling and a soft output limiter.  The chain
//! runs per phrase in the order documented in `README.md`: formant warp
//! before TD-PSOLA, then breath, EQ and gain/limiter after it.  All stages
//! bypass themselves exactly at neutral values, so neutral rendering keeps
//! the original path and adds no latency.
//!
//! The twelve canonical presets (`neutral`, `warm`, `bright`, `soft`, `young`,
//! `deep`, `radio`, `resonant`, `whisper`, `velvet`, `warmbreath`, `softlow`)
//! are built in; a voice pack may override or add personas with an optional
//! `presets.toml` file validated when the pack is opened.

use std::collections::{BTreeMap, HashSet};
use std::f32::consts::PI;
use std::path::Path;
use std::sync::OnceLock;

/// Canonical built-in preset names in `zarya_tts_preset_names()` order.
pub const DEFAULT_PRESET_NAMES: [&str; 12] = [
    "neutral",
    "warm",
    "bright",
    "soft",
    "young",
    "deep",
    "radio",
    "resonant",
    "whisper",
    "velvet",
    "warmbreath",
    "softlow",
];

/// Comma-separated canonical preset names (static C ABI string).
pub const DEFAULT_PRESET_LIST: &str =
    "neutral,warm,bright,soft,young,deep,radio,resonant,whisper,velvet,warmbreath,softlow";

pub const MIN_FORMANT_SCALE: f32 = 0.90;
pub const MAX_FORMANT_SCALE: f32 = 1.10;
pub const MIN_EQ_LOW_DB: f32 = -3.0;
pub const MAX_EQ_LOW_DB: f32 = 3.0;
pub const MIN_EQ_PRESENCE_DB: f32 = -2.5;
pub const MAX_EQ_PRESENCE_DB: f32 = 2.5;
pub const MIN_EQ_HIGH_DB: f32 = -3.0;
pub const MAX_EQ_HIGH_DB: f32 = 3.0;
pub const MIN_BREATH_DB: f32 = -30.0;
pub const MAX_BREATH_DB: f32 = -12.0;
pub const MIN_PAUSE_SCALE: f32 = 0.5;
pub const MAX_PAUSE_SCALE: f32 = 1.5;
pub const MIN_PITCH_SEMITONES: f32 = -5.0;
pub const MAX_PITCH_SEMITONES: f32 = 7.0;

/// Explicit-style override bits (mirrored by `ZARYA_TTS_PARAM_*` in C).
pub const FLAG_FORMANT_SET: u32 = 0x1;
pub const FLAG_EQ_LOW_SET: u32 = 0x2;
pub const FLAG_EQ_PRESENCE_SET: u32 = 0x4;
pub const FLAG_EQ_HIGH_SET: u32 = 0x8;
pub const FLAG_BREATH_SET: u32 = 0x10;
pub const FLAG_PAUSE_SET: u32 = 0x20;
pub const FLAG_PITCH_SEMITONES_SET: u32 = 0x40;

#[derive(Clone, Debug, PartialEq)]
pub struct StyleConfig {
    /// Pitch offset in semitones applied on top of the requested pitch.
    pub pitch_semitones: f32,
    /// Formant envelope frequency-axis warp (1.0 neutral, >1 higher formants).
    pub formant_scale: f32,
    /// Low shelf gain in dB centred around 250 Hz.
    pub eq_low_db: f32,
    /// Presence peak gain in dB centred around 3 kHz.
    pub eq_presence_db: f32,
    /// High shelf gain in dB centred around 5 kHz.
    pub eq_high_db: f32,
    /// Aspiration noise level in dB relative to voiced RMS; `0.0` disables.
    pub breath_db: f32,
    /// Pause-duration multiplier (1.0 neutral).
    pub pause_scale: f32,
}

impl Default for StyleConfig {
    fn default() -> Self {
        Self {
            pitch_semitones: 0.0,
            formant_scale: 1.0,
            eq_low_db: 0.0,
            eq_presence_db: 0.0,
            eq_high_db: 0.0,
            breath_db: 0.0,
            pause_scale: 1.0,
        }
    }
}

fn finite_or(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        default
    }
}

impl StyleConfig {
    /// Clamp every field into the documented safe range.  Non-finite values
    /// and non-positive factors fall back to their neutral defaults.
    pub fn clamped(&self) -> Self {
        let formant = finite_or(self.formant_scale, 1.0);
        let pause = finite_or(self.pause_scale, 1.0);
        let breath = finite_or(self.breath_db, 0.0);
        Self {
            pitch_semitones: finite_or(self.pitch_semitones, 0.0)
                .clamp(MIN_PITCH_SEMITONES, MAX_PITCH_SEMITONES),
            formant_scale: if formant > 0.0 {
                formant.clamp(MIN_FORMANT_SCALE, MAX_FORMANT_SCALE)
            } else {
                1.0
            },
            eq_low_db: finite_or(self.eq_low_db, 0.0).clamp(MIN_EQ_LOW_DB, MAX_EQ_LOW_DB),
            eq_presence_db: finite_or(self.eq_presence_db, 0.0)
                .clamp(MIN_EQ_PRESENCE_DB, MAX_EQ_PRESENCE_DB),
            eq_high_db: finite_or(self.eq_high_db, 0.0).clamp(MIN_EQ_HIGH_DB, MAX_EQ_HIGH_DB),
            breath_db: if breath < 0.0 {
                breath.clamp(MIN_BREATH_DB, MAX_BREATH_DB)
            } else {
                0.0
            },
            pause_scale: if pause > 0.0 {
                pause.clamp(MIN_PAUSE_SCALE, MAX_PAUSE_SCALE)
            } else {
                1.0
            },
        }
    }

    pub fn active(&self) -> bool {
        (self.formant_scale - 1.0).abs() > 0.003
            || self.eq_low_db.abs() > 0.01
            || self.eq_presence_db.abs() > 0.01
            || self.eq_high_db.abs() > 0.01
            || self.breath_db < -0.05
            || (self.pause_scale - 1.0).abs() > 0.01
            || self.pitch_semitones.abs() > 0.01
    }

    pub fn pitch_multiplier(&self) -> f32 {
        2.0f32.powf(self.pitch_semitones / 12.0)
    }
}

fn preset_map() -> Vec<(&'static str, StyleConfig)> {
    let p = |pitch_semitones: f32,
             formant_scale: f32,
             eq_low_db: f32,
             eq_presence_db: f32,
             eq_high_db: f32,
             breath_db: f32,
             pause_scale: f32| StyleConfig {
        pitch_semitones,
        formant_scale,
        eq_low_db,
        eq_presence_db,
        eq_high_db,
        breath_db,
        pause_scale,
    };
    vec![
        ("neutral", StyleConfig::default()),
        ("warm", p(-0.20, 0.975, 2.6, 0.5, -1.3, -20.0, 1.08)),
        ("bright", p(0.10, 1.025, 0.0, 0.7, 2.2, -24.0, 0.95)),
        ("soft", p(-0.10, 1.005, 1.2, -0.8, -1.8, -19.0, 1.06)),
        ("young", p(0.20, 1.045, 0.2, 0.8, 1.4, -24.0, 0.96)),
        ("deep", p(-0.60, 0.945, 2.8, 0.2, -1.6, -22.0, 1.08)),
        ("radio", p(0.05, 0.990, 1.6, 2.2, 0.9, -28.0, 0.95)),
        ("resonant", p(0.0, 1.015, 0.6, 2.0, 0.3, -25.0, 1.02)),
        ("whisper", p(0.05, 1.015, 0.2, 0.2, -0.6, -14.0, 1.08)),
        ("velvet", p(-0.30, 0.975, 2.8, 0.6, -2.0, -28.0, 1.06)),
        ("warmbreath", p(-0.35, 0.970, 2.8, 0.4, -1.6, -17.0, 1.08)),
        ("softlow", p(-0.80, 0.950, 2.2, -0.4, -2.2, -28.0, 1.10)),
    ]
}

fn canonical_alias(name: &str) -> Option<&'static str> {
    match name {
        "neutral" | "none" | "default" => Some("neutral"),
        "warm" => Some("warm"),
        "bright" => Some("bright"),
        "soft" => Some("soft"),
        "young" | "youthful" => Some("young"),
        "deep" => Some("deep"),
        "radio" => Some("radio"),
        "resonant" => Some("resonant"),
        "whisper" => Some("whisper"),
        "velvet" | "smooth" => Some("velvet"),
        "warmbreath" | "warm+breath" | "warm-breath" | "warm_breath" => Some("warmbreath"),
        "softlow" | "soft+low" | "soft-low" | "soft_low" => Some("softlow"),
        _ => None,
    }
}

/// Built-in presets plus optional persona overrides/additions from a pack.
#[derive(Clone, Debug)]
pub struct PresetTable {
    presets: BTreeMap<String, StyleConfig>,
    extra_names: Vec<String>,
}

impl Default for PresetTable {
    fn default() -> Self {
        let mut presets = BTreeMap::new();
        for (name, cfg) in preset_map() {
            presets.insert(name.to_string(), cfg);
        }
        Self {
            presets,
            extra_names: Vec::new(),
        }
    }
}

impl PresetTable {
    /// Canonical names in built-in order followed by sorted pack additions.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = DEFAULT_PRESET_NAMES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        names.extend(self.extra_names.iter().cloned());
        names
    }

    pub fn resolve(&self, name: &str) -> Result<StyleConfig, String> {
        let key = name.trim().to_ascii_lowercase();
        if let Some(cfg) = self.presets.get(&key) {
            return Ok(cfg.clone());
        }
        if let Some(canon) = canonical_alias(&key) {
            if let Some(cfg) = self.presets.get(canon) {
                return Ok(cfg.clone());
            }
        }
        Err(format!(
            "unknown preset '{key}' (available: {})",
            self.names().join(", ")
        ))
    }

    /// Load an optional `presets.toml` from a pack directory.  A missing file
    /// yields the built-in table; a malformed/invalid file is an error naming
    /// the file and line so pack validation fails on open.
    pub fn load_pack(dir: &Path) -> Result<Self, String> {
        let path = dir.join("presets.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("read {}: {e}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut table = Self::default();
        let mut section: Option<(String, StyleConfig, HashSet<String>)> = None;
        let mut seen_sections: HashSet<String> = HashSet::new();

        fn flush(
            table: &mut PresetTable,
            section: &mut Option<(String, StyleConfig, HashSet<String>)>,
        ) -> Result<(), String> {
            if let Some((name, cfg, _keys)) = section.take() {
                let val = cfg.strict_clamped("presets.toml")?;
                if !DEFAULT_PRESET_NAMES.contains(&name.as_str()) {
                    table.extra_names.push(name.clone());
                }
                table.presets.insert(name, val);
            }
            Ok(())
        }

        for (idx, raw) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                let Some(inner) = rest.strip_suffix(']') else {
                    return Err(format!("line {line_no}: unterminated table header"));
                };
                flush(&mut table, &mut section)?;
                let inner = inner.trim();
                let Some(name_raw) = inner.strip_prefix("personas.") else {
                    return Err(format!(
                        "line {line_no}: only [personas.<name>] tables are supported"
                    ));
                };
                let name = name_raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim()
                    .to_ascii_lowercase();
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(format!("line {line_no}: invalid persona name '{name_raw}'"));
                }
                if !seen_sections.insert(name.clone()) {
                    return Err(format!("line {line_no}: duplicate persona '{name}'"));
                }
                section = Some((name, StyleConfig::default(), HashSet::new()));
                continue;
            }
            let Some((name, cfg, keys)) = section.as_mut() else {
                return Err(format!(
                    "line {line_no}: key outside a [personas.<name>] table"
                ));
            };
            let Some((key_raw, value_raw)) = line.split_once('=') else {
                return Err(format!("line {line_no}: expected key = value"));
            };
            let key = key_raw.trim().to_ascii_lowercase();
            let value_raw = value_raw.trim();
            if !keys.insert(key.clone()) {
                return Err(format!(
                    "line {line_no}: duplicate key '{key}' in persona '{name}'"
                ));
            }
            let value: f32 = value_raw
                .parse()
                .map_err(|_| format!("line {line_no}: invalid number '{value_raw}'"))?;
            if !value.is_finite() {
                return Err(format!("line {line_no}: non-finite value for '{key}'"));
            }
            match key.as_str() {
                "pitch_semitones" => {
                    check_range(
                        key.as_str(),
                        value,
                        MIN_PITCH_SEMITONES,
                        MAX_PITCH_SEMITONES,
                        line_no,
                    )?;
                    cfg.pitch_semitones = value;
                }
                "formant_scale" => {
                    check_range(
                        key.as_str(),
                        value,
                        MIN_FORMANT_SCALE,
                        MAX_FORMANT_SCALE,
                        line_no,
                    )?;
                    cfg.formant_scale = value;
                }
                "eq_low_db" => {
                    check_range(key.as_str(), value, MIN_EQ_LOW_DB, MAX_EQ_LOW_DB, line_no)?;
                    cfg.eq_low_db = value;
                }
                "eq_presence_db" => {
                    check_range(
                        key.as_str(),
                        value,
                        MIN_EQ_PRESENCE_DB,
                        MAX_EQ_PRESENCE_DB,
                        line_no,
                    )?;
                    cfg.eq_presence_db = value;
                }
                "eq_high_db" => {
                    check_range(key.as_str(), value, MIN_EQ_HIGH_DB, MAX_EQ_HIGH_DB, line_no)?;
                    cfg.eq_high_db = value;
                }
                "breath_db" => {
                    if value != 0.0 {
                        check_range(key.as_str(), value, MIN_BREATH_DB, MAX_BREATH_DB, line_no)?;
                    }
                    cfg.breath_db = value;
                }
                "pause_scale" => {
                    check_range(
                        key.as_str(),
                        value,
                        MIN_PAUSE_SCALE,
                        MAX_PAUSE_SCALE,
                        line_no,
                    )?;
                    cfg.pause_scale = value;
                }
                other => {
                    return Err(format!(
                        "line {line_no}: unknown key '{other}' in persona '{name}'"
                    ))
                }
            }
        }
        flush(&mut table, &mut section)?;
        table.extra_names.sort();
        table.extra_names.dedup();
        Ok(table)
    }
}

impl StyleConfig {
    /// Validate values loaded from a pack file without silently clamping.
    fn strict_clamped(&self, context: &str) -> Result<Self, String> {
        let check = |name: &str, v: f32, lo: f32, hi: f32| -> Result<(), String> {
            if v.is_finite() && (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{context}: {name}={v} outside [{lo}, {hi}]"))
            }
        };
        check(
            "pitch_semitones",
            self.pitch_semitones,
            MIN_PITCH_SEMITONES,
            MAX_PITCH_SEMITONES,
        )?;
        check(
            "formant_scale",
            self.formant_scale,
            MIN_FORMANT_SCALE,
            MAX_FORMANT_SCALE,
        )?;
        check("eq_low_db", self.eq_low_db, MIN_EQ_LOW_DB, MAX_EQ_LOW_DB)?;
        check(
            "eq_presence_db",
            self.eq_presence_db,
            MIN_EQ_PRESENCE_DB,
            MAX_EQ_PRESENCE_DB,
        )?;
        check(
            "eq_high_db",
            self.eq_high_db,
            MIN_EQ_HIGH_DB,
            MAX_EQ_HIGH_DB,
        )?;
        if self.breath_db != 0.0 {
            check("breath_db", self.breath_db, MIN_BREATH_DB, MAX_BREATH_DB)?;
        }
        check(
            "pause_scale",
            self.pause_scale,
            MIN_PAUSE_SCALE,
            MAX_PAUSE_SCALE,
        )?;
        Ok(self.clone())
    }
}

fn check_range(name: &str, v: f32, lo: f32, hi: f32, line_no: usize) -> Result<(), String> {
    if v.is_finite() && (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(format!("line {line_no}: {name}={v} outside [{lo}, {hi}]"))
    }
}

// ---------------------------------------------------------------------------
// Formant envelope warp (STFT magnitude-envelope frequency-axis warp)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Cx {
    re: f32,
    im: f32,
}

struct FftPlan {
    n: usize,
    bitrev: Vec<u16>,
    tw_fwd: Vec<Vec<Cx>>,
    tw_inv: Vec<Vec<Cx>>,
}

impl FftPlan {
    fn new(n: usize) -> Self {
        let bits = n.trailing_zeros();
        let mut bitrev = vec![0u16; n];
        for (i, slot) in bitrev.iter_mut().enumerate() {
            let mut x = i;
            let mut r = 0usize;
            for _ in 0..bits {
                r = (r << 1) | (x & 1);
                x >>= 1;
            }
            *slot = r as u16;
        }
        let mut tw_fwd = Vec::new();
        let mut tw_inv = Vec::new();
        let mut len = 2usize;
        while len <= n {
            let half = len / 2;
            let step = 2.0f32 * PI / len as f32;
            let mut f = Vec::with_capacity(half);
            let mut inv = Vec::with_capacity(half);
            for k in 0..half {
                let a = step * k as f32;
                f.push(Cx {
                    re: a.cos(),
                    im: -a.sin(),
                });
                inv.push(Cx {
                    re: a.cos(),
                    im: a.sin(),
                });
            }
            tw_fwd.push(f);
            tw_inv.push(inv);
            len <<= 1;
        }
        Self {
            n,
            bitrev,
            tw_fwd,
            tw_inv,
        }
    }

    fn transform(&self, buf: &mut [Cx], inverse: bool) {
        let n = self.n;
        debug_assert_eq!(buf.len(), n);
        for i in 0..n {
            let j = self.bitrev[i] as usize;
            if i < j {
                buf.swap(i, j);
            }
        }
        let mut len = 2usize;
        let mut stage = 0usize;
        while len <= n {
            let half = len / 2;
            let tw = if inverse {
                &self.tw_inv[stage]
            } else {
                &self.tw_fwd[stage]
            };
            let mut start = 0usize;
            while start < n {
                for k in 0..half {
                    let u = buf[start + k];
                    let w = tw[k];
                    let v = buf[start + k + half];
                    let tv = Cx {
                        re: v.re * w.re - v.im * w.im,
                        im: v.re * w.im + v.im * w.re,
                    };
                    buf[start + k] = Cx {
                        re: u.re + tv.re,
                        im: u.im + tv.im,
                    };
                    buf[start + k + half] = Cx {
                        re: u.re - tv.re,
                        im: u.im - tv.im,
                    };
                }
                start += len;
            }
            len <<= 1;
            stage += 1;
        }
        if inverse {
            let inv = 1.0 / n as f32;
            for b in buf.iter_mut() {
                b.re *= inv;
                b.im *= inv;
            }
        }
    }
}

/// Warp the spectral envelope along the frequency axis (VTLN-like) while
/// preserving duration and pitch.  `scale` > 1 raises formants, < 1 lowers
/// them.  Neutral values (<0.3% from 1.0) bypass entirely.
pub fn formant_warp(buf: &mut [i16], sr: u32, scale: f32) {
    let scale = finite_or(scale, 1.0);
    if (scale - 1.0).abs() <= 0.003 || buf.len() < 64 {
        return;
    }
    let scale = scale.clamp(MIN_FORMANT_SCALE, MAX_FORMANT_SCALE);
    const N: usize = 512;
    const HOP: usize = N / 4;
    const CUTOFF: usize = 40;
    const HALF: usize = N / 2;

    static PLAN: OnceLock<FftPlan> = OnceLock::new();
    static WINDOW: OnceLock<[f32; N]> = OnceLock::new();
    let plan = PLAN.get_or_init(|| FftPlan::new(N));
    let window = WINDOW.get_or_init(|| {
        std::array::from_fn(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos())
    });
    let xlen = buf.len();
    let pad = N;
    let plen = xlen + 2 * pad;
    let mut padded = vec![0f32; plen];
    for (i, &s) in buf.iter().enumerate() {
        padded[pad + i] = s as f32 / 32768.0;
    }
    let mut ola = vec![0f32; plen];
    let mut spec = vec![Cx::default(); N];
    let mut cep = vec![Cx::default(); N];
    let mut env_log = vec![0f32; HALF + 1];
    let mut prev_gain = vec![1f32; HALF + 1];
    let inv_scale = 1.0 / scale;
    let max_bin = HALF as f32;

    let mut start = 0usize;
    while start + N <= plen {
        for i in 0..N {
            spec[i] = Cx {
                re: padded[start + i] * window[i],
                im: 0.0,
            };
        }
        plan.transform(&mut spec, false);
        cep[0] = Cx {
            re: (spec[0].re.hypot(spec[0].im) + 1e-9).ln(),
            im: 0.0,
        };
        for k in 1..HALF {
            let l = (spec[k].re.hypot(spec[k].im) + 1e-9).ln();
            cep[k] = Cx { re: l, im: 0.0 };
            cep[N - k] = Cx { re: l, im: 0.0 };
        }
        cep[HALF] = Cx {
            re: (spec[HALF].re.hypot(spec[HALF].im) + 1e-9).ln(),
            im: 0.0,
        };
        plan.transform(&mut cep, true);
        // Real cepstrum of an even spectrum is real; keep low quefrencies.
        for k in CUTOFF + 1..N - CUTOFF {
            cep[k] = Cx::default();
        }
        for k in 0..N {
            cep[k].im = 0.0;
        }
        for k in 1..=CUTOFF.min(HALF) {
            if k < N - k {
                cep[N - k] = cep[k];
            }
        }
        plan.transform(&mut cep, false);
        for k in 0..=HALF {
            env_log[k] = cep[k].re;
        }
        for k in 0..=HALF {
            let src = (k as f32 * inv_scale).clamp(0.0, max_bin);
            let lo = src.floor() as usize;
            let hi = (lo + 1).min(HALF);
            let frac = src - lo as f32;
            let le_new = env_log[lo] * (1.0 - frac) + env_log[hi] * frac;
            let g_new = (le_new - env_log[k]).clamp(-4.0, 4.0).exp();
            let gain = 0.5 * prev_gain[k] + 0.5 * g_new;
            prev_gain[k] = gain;
            if k == 0 {
                spec[0].re *= gain;
                spec[0].im = 0.0;
            } else if k == HALF {
                spec[HALF].re *= gain;
                spec[HALF].im = 0.0;
            } else {
                let re = spec[k].re * gain;
                let im = spec[k].im * gain;
                spec[k] = Cx { re, im };
                spec[N - k] = Cx { re, im: -im };
            }
        }
        plan.transform(&mut spec, true);
        for i in 0..N {
            ola[start + i] += spec[i].re * window[i];
        }
        start += HOP;
    }
    // Periodic Hann^2 at 75% overlap sums to 1.5; zero padding puts the full
    // original signal in the interior where that overlap is complete.
    let samples = &mut ola[pad..pad + buf.len()];
    for v in samples.iter_mut() {
        *v *= 32768.0 / 1.5;
    }
    write_pcm(samples, buf, sr, 32767.0);
}

// ---------------------------------------------------------------------------
// Biquad EQ (low shelf ~250 Hz, presence peak ~3 kHz, high shelf ~5 kHz)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

impl Biquad {
    fn low_shelf(sr: f32, fc: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::default();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (fc / sr).min(0.45);
        let cos = w0.cos();
        let sin = w0.sin();
        let alpha = sin / 2.0 * 2.0f32.sqrt();
        let beta = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) + (a - 1.0) * cos + beta;
        Self {
            b0: a * ((a + 1.0) - (a - 1.0) * cos + beta) / a0,
            b1: 2.0 * a * ((a - 1.0) - (a + 1.0) * cos) / a0,
            b2: a * ((a + 1.0) - (a - 1.0) * cos - beta) / a0,
            a1: -2.0 * ((a - 1.0) + (a + 1.0) * cos) / a0,
            a2: ((a + 1.0) + (a - 1.0) * cos - beta) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn high_shelf(sr: f32, fc: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::default();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (fc / sr).min(0.45);
        let cos = w0.cos();
        let sin = w0.sin();
        let alpha = sin / 2.0 * 2.0f32.sqrt();
        let beta = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos + beta;
        Self {
            b0: a * ((a + 1.0) + (a - 1.0) * cos + beta) / a0,
            b1: -2.0 * a * ((a - 1.0) + (a + 1.0) * cos) / a0,
            b2: a * ((a + 1.0) + (a - 1.0) * cos - beta) / a0,
            a1: 2.0 * ((a - 1.0) - (a + 1.0) * cos) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos - beta) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn peaking(sr: f32, fc: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::default();
        }
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (fc / sr).min(0.45);
        let cos = w0.cos();
        let sin = w0.sin();
        let alpha = sin / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Apply the three-band EQ in place.  Neutral EQ values bypass entirely.
pub fn apply_eq(buf: &mut [i16], sr: u32, cfg: &StyleConfig) {
    if cfg.eq_low_db.abs() < 0.01 && cfg.eq_presence_db.abs() < 0.01 && cfg.eq_high_db.abs() < 0.01
    {
        return;
    }
    // Cover the voice's fundamental through its ordinary sentence range.
    let mut low = Biquad::low_shelf(sr as f32, 250.0, cfg.eq_low_db);
    let mut presence = Biquad::peaking(sr as f32, 3000.0, 1.2, cfg.eq_presence_db);
    let mut high = Biquad::high_shelf(sr as f32, 5000.0, cfg.eq_high_db);
    let mut samples: Vec<_> = buf
        .iter()
        .map(|&s| high.process(presence.process(low.process(s as f32))))
        .collect();
    write_pcm(&mut samples, buf, sr, 32767.0);
}

// ---------------------------------------------------------------------------
// Breath noise mix (envelope-shaped band-limited aspiration on voiced frames)
// ---------------------------------------------------------------------------

fn next_noise(rng: &mut u32) -> f32 {
    let mut r = *rng;
    r ^= r << 13;
    r ^= r >> 17;
    r ^= r << 5;
    *rng = r;
    (r as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Mix deterministic envelope-shaped band-limited breath noise into `buf`.
/// `breath_db` is the noise RMS in dB relative to the active (voiced) signal
/// RMS; `0.0` (or any non-negative value) disables.  Negative values clamp to
/// `[-30, -12]` dB.  The same `seed` always produces identical output.
pub fn mix_breath(buf: &mut [i16], sr: u32, breath_db: f32, seed: u32) {
    let db = finite_or(breath_db, 0.0);
    if db >= -0.01 || buf.is_empty() {
        return;
    }
    let db = db.clamp(MIN_BREATH_DB, MAX_BREATH_DB);
    let n = buf.len();
    let sr_f = sr.max(8000) as f32;
    let attack = 1.0 - (-1.0 / (sr_f * 0.020)).exp();
    let release = 1.0 - (-1.0 / (sr_f * 0.080)).exp();
    let hp_a = 1.0 - (-2.0 * PI * 300.0 / sr_f).exp();
    let lp_a = 1.0 - (-2.0 * PI * 2500.0 / sr_f).exp();

    let peak = buf.iter().map(|&s| (s as f32).abs()).fold(0.0f32, f32::max);
    if peak < 32.0 {
        return;
    }
    let active_thresh = (peak * 0.02).max(16.0);

    let mut env = vec![0f32; n];
    let mut e = 0f32;
    let mut env_sq = 0f64;
    let mut sig_sq = 0f64;
    let mut active_count = 0usize;
    for i in 0..n {
        let x = buf[i] as f32;
        let ax = x.abs();
        let a = if ax > e { attack } else { release };
        e += a * (ax - e);
        env[i] = e;
        env_sq += (e as f64) * (e as f64);
        if ax > active_thresh {
            sig_sq += (x as f64) * (x as f64);
            active_count += 1;
        }
    }
    if env_sq <= 1e-9 || active_count == 0 {
        return;
    }
    let active_rms = (sig_sq / active_count as f64).sqrt() as f32;
    if active_rms <= 1e-6 {
        return;
    }
    let target_rms = active_rms * 10.0f32.powf(db / 20.0);

    let mut rng = seed ^ 0x9e37_79b9;
    if rng == 0 {
        rng = 0x1234_5678;
    }
    let mut hp_lp = 0f32;
    let mut lp1 = 0f32;
    let mut lp2 = 0f32;
    let mut noise = vec![0f32; n];
    let mut joint_sq = 0f64;
    for i in 0..n {
        let white = next_noise(&mut rng);
        hp_lp += hp_a * (white - hp_lp);
        let hp = white - hp_lp;
        lp1 += lp_a * (hp - lp1);
        lp2 += lp_a * (lp1 - lp2);
        noise[i] = lp2;
        let v = noise[i] as f64 * env[i] as f64;
        joint_sq += v * v;
    }
    if joint_sq <= 1e-12 {
        return;
    }
    let k = target_rms as f64 / (joint_sq / n as f64).sqrt();
    for i in 0..n {
        let add = (noise[i] as f64 * k * env[i] as f64) as f32;
        noise[i] = buf[i] as f32 + add;
    }
    write_pcm(&mut noise, buf, sr, 32767.0);
}

// ---------------------------------------------------------------------------
// Output tone / gain / soft limiter
// ---------------------------------------------------------------------------

const OUTPUT_PEAK: f32 = 24000.0;

/// The complete phrase is available. Follow future peaks backwards for a
/// gradual attack and past peaks forwards for a slower release. This keeps
/// the waveform proportional through a loud cycle, including before the peak.
pub(crate) fn write_pcm(samples: &mut [f32], dst: &mut [i16], sr: u32, ceiling: f32) {
    debug_assert_eq!(samples.len(), dst.len());
    control_peaks(samples, sr, ceiling);
    for (slot, &v) in dst.iter_mut().zip(samples.iter()) {
        *slot = v.round() as i16;
    }
}

fn control_peaks(samples: &mut [f32], sr: u32, ceiling: f32) {
    if samples.iter().any(|v| v.abs() > ceiling) {
        let sr = sr.max(1) as f32;
        // Decay the excess above the ceiling. Decaying the whole peak
        // releases almost instantly on small overshoots, so each cycle
        // of a sustained vowel gets a separate burst of gain.
        let attack = (-1.0 / (0.0015 * sr)).exp();
        let release = (-1.0 / (0.0075 * sr)).exp();
        // Hold the gain through the crest of a waveform. Otherwise every
        // increasing sample on the way to a peak would hit the ceiling.
        let hold = (sr * 0.0015).round() as usize;
        let mut remaining = 0;
        let mut peak = 0.0;
        let mut envelope = Vec::with_capacity(samples.len());
        for &v in samples.iter().rev() {
            let excess = (v.abs() - ceiling).max(0.0);
            if excess >= peak {
                peak = excess;
                remaining = hold;
            } else if remaining > 0 {
                remaining -= 1;
            } else {
                peak = (peak * attack).max(excess);
            }
            envelope.push(peak);
        }
        peak = 0.0;
        remaining = 0;
        for (v, ahead) in samples.iter_mut().zip(envelope.into_iter().rev()) {
            if ahead >= peak {
                peak = ahead;
                remaining = hold;
            } else if remaining > 0 {
                remaining -= 1;
            } else {
                peak = (peak * release).max(ahead);
            }
            *v *= ceiling / (ceiling + peak);
        }
    }
}

pub(crate) fn active_level(buf: &[i16], sr: u32) -> f32 {
    let frame = (sr as usize / 50).max(1);
    let mut squares = 0.0;
    let mut count = 0;
    for window in buf.chunks(frame) {
        let energy: f64 = window.iter().map(|&s| f64::from(s).powi(2)).sum();
        if energy > (window.len() as f64) * 400.0 * 400.0 {
            squares += energy;
            count += window.len();
        }
    }
    (squares / count.max(1) as f64).sqrt() as f32
}

// An isolated letter can consist almost entirely of a loud vowel. A
// short command can contain only a few voiced cycles. Apply one gain
// across the utterance so the release of a consonant stays proportional
// to the vowel. Only use extra gain for quiet items with peak headroom.
pub(crate) fn isolated_gain(buf: &[i16], level: f32) -> f32 {
    let ratio = 4400.0 / level.max(1.0);
    let target = ratio.powf(0.88).clamp(0.40, 1.90);
    if target <= 1.0 {
        return target;
    }
    let peak = buf.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
    let headroom = 20500.0 / f32::from(peak.max(1));
    let nominal = ratio.powf(0.57).min(1.35);
    target.min(headroom.max(nominal))
}

// Work on the peak envelope, keeping each cycle proportional. Both
// endpoints of the gain ramp see the entire block being rendered.
// This bounds every sample without flattening the tops of vowels.
pub(crate) fn speech_output(buf: &mut [i16], gain: f32, sr: u32) {
    const LIMIT: f32 = 21000.0;
    let gain = gain.clamp(0.0, 8.0);
    let block = (sr as usize * 5 / 1000).max(1);
    let peak =
        |chunk: &[i16]| chunk.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0) as f32 * gain;
    let compression = |value: f32| {
        let knee = 0.8 * LIMIT;
        if value <= knee {
            return 1.0;
        }
        let excess = value - knee;
        let t = excess / (LIMIT - knee);
        (knee + excess / (1.0 + t * t).sqrt()) / value
    };
    let mut previous = peak(&buf[..buf.len().min(block)]);
    let mut from = compression(previous);
    let mut rest = buf;
    while !rest.is_empty() {
        let (chunk, tail) = rest.split_at_mut(rest.len().min(block));
        let next = peak(&tail[..tail.len().min(block)]);
        let to = compression(previous.max(next)).min(from + (1.0 - from) * 0.25);
        for (i, s) in chunk.iter_mut().enumerate() {
            let t = i as f32 / block as f32;
            let smooth = t * t * (3.0 - 2.0 * t);
            *s = (f32::from(*s) * gain * (from + (to - from) * smooth)).round() as i16;
        }
        rest = tail;
        from = to;
        previous = next;
    }
}

/// Apply tone and gain with headroom for playback and resampling.
pub fn apply_output(buf: &mut [i16], gain: f32, tone: f32) {
    apply_output_at_rate(buf, gain, tone, 22050);
}

pub(crate) fn apply_output_at_rate(buf: &mut [i16], gain: f32, tone: f32, sr: u32) {
    let gain = if gain.is_finite() {
        gain.clamp(0.0, 8.0)
    } else {
        1.0
    };
    let tone = if tone.is_finite() {
        tone.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if gain <= 0.0 {
        for s in buf.iter_mut() {
            *s = 0;
        }
        return;
    }
    let tone_active = tone.abs() > 1e-4;
    if !tone_active && (gain - 1.0).abs() < 1e-6 {
        let needs_limit = buf.iter().any(|&s| (s as f32).abs() > OUTPUT_PEAK);
        if !needs_limit {
            return;
        }
    }
    let a = if tone_active {
        1.0 - (tone.abs() * 0.85).min(0.95)
    } else {
        0.0
    };
    let mut lp = 0f32;
    let mut samples = Vec::with_capacity(buf.len());
    for &s in buf.iter() {
        let mut v = s as f32;
        if tone_active {
            lp += a * (v - lp);
            v = if tone > 0.0 {
                v + tone * (v - lp)
            } else {
                lp + (1.0 - (-tone)) * (v - lp) * 0.5
            };
        }
        samples.push(v * gain);
    }
    write_pcm(&mut samples, buf, sr, OUTPUT_PEAK);
}

/// List the static built-in preset names as a NUL-terminated C string.
pub fn default_preset_list_cstr() -> &'static std::ffi::CStr {
    static NAMES: OnceLock<std::ffi::CString> = OnceLock::new();
    NAMES
        .get_or_init(|| {
            std::ffi::CString::new(DEFAULT_PRESET_LIST).expect("preset names contain no NUL")
        })
        .as_c_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_i16(x: &[i16]) -> f32 {
        if x.is_empty() {
            return 0.0;
        }
        ((x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>()) / x.len() as f64).sqrt() as f32
    }

    fn sine(n: usize, freq: f32, sr: f32, amp: f32) -> Vec<i16> {
        (0..n)
            .map(|i| {
                (amp * (2.0 * PI * freq * i as f32 / sr).sin() * 32767.0)
                    .round()
                    .clamp(-32768.0, 32767.0) as i16
            })
            .collect()
    }

    #[test]
    fn presets_parse_aliases_and_error() {
        let table = PresetTable::default();
        assert_eq!(table.names().len(), 12);
        for (alias, canonical) in [
            ("none", "neutral"),
            ("default", "neutral"),
            ("youthful", "young"),
            ("smooth", "velvet"),
            ("warm+breath", "warmbreath"),
            ("warm-breath", "warmbreath"),
            ("warm_breath", "warmbreath"),
            ("soft+low", "softlow"),
            ("soft-low", "softlow"),
            ("soft_low", "softlow"),
        ] {
            assert_eq!(
                table.resolve(alias).unwrap(),
                table.resolve(canonical).unwrap(),
                "{alias} != {canonical}"
            );
        }
        let neutral = table.resolve("neutral").unwrap();
        assert_eq!(neutral, StyleConfig::default());
        assert!(!neutral.active());
        let err = table.resolve("nope").unwrap_err();
        assert!(err.contains("unknown preset 'nope'"));
        assert!(err.contains("neutral, warm, bright"));
        assert!(err.contains("softlow"));
    }

    #[test]
    fn presets_are_bounded_and_distinct() {
        let table = PresetTable::default();
        let mut seen: Vec<(String, StyleConfig)> = Vec::new();
        for name in DEFAULT_PRESET_NAMES {
            let cfg = table.resolve(name).unwrap();
            assert_eq!(cfg, cfg.clamped(), "{name} not clamped");
            assert!((MIN_FORMANT_SCALE..=MAX_FORMANT_SCALE).contains(&cfg.formant_scale));
            assert!((MIN_EQ_LOW_DB..=MAX_EQ_LOW_DB).contains(&cfg.eq_low_db));
            assert!((MIN_EQ_PRESENCE_DB..=MAX_EQ_PRESENCE_DB).contains(&cfg.eq_presence_db));
            assert!((MIN_EQ_HIGH_DB..=MAX_EQ_HIGH_DB).contains(&cfg.eq_high_db));
            assert!(
                cfg.breath_db == 0.0 || (MIN_BREATH_DB..=MAX_BREATH_DB).contains(&cfg.breath_db)
            );
            assert!((MIN_PAUSE_SCALE..=MAX_PAUSE_SCALE).contains(&cfg.pause_scale));
            assert!((MIN_PITCH_SEMITONES..=MAX_PITCH_SEMITONES).contains(&cfg.pitch_semitones));
            if name == "neutral" {
                assert!(!cfg.active());
            } else {
                assert!(cfg.active(), "{name} should be active");
            }
            seen.push((name.to_string(), cfg));
        }
        // Every non-neutral preset must be measurably different from every
        // other preset in at least one parameter.
        for i in 0..seen.len() {
            for j in i + 1..seen.len() {
                if seen[i].0 == "neutral" || seen[j].0 == "neutral" {
                    continue;
                }
                let (a, b) = (&seen[i].1, &seen[j].1);
                let differs = (a.formant_scale - b.formant_scale).abs() > 0.01
                    || (a.eq_low_db - b.eq_low_db).abs() > 0.1
                    || (a.eq_presence_db - b.eq_presence_db).abs() > 0.1
                    || (a.eq_high_db - b.eq_high_db).abs() > 0.1
                    || (a.breath_db - b.breath_db).abs() > 1.0
                    || (a.pause_scale - b.pause_scale).abs() > 0.015
                    || (a.pitch_semitones - b.pitch_semitones).abs() > 0.05;
                assert!(
                    differs,
                    "presets {} and {} are identical",
                    seen[i].0, seen[j].0
                );
            }
        }
    }

    #[test]
    fn clamping_sanitises_wild_values() {
        let wild = StyleConfig {
            pitch_semitones: 100.0,
            formant_scale: 5.0,
            eq_low_db: 100.0,
            eq_presence_db: -100.0,
            eq_high_db: 99.0,
            breath_db: -200.0,
            pause_scale: 100.0,
        };
        let c = wild.clamped();
        assert_eq!(c.pitch_semitones, MAX_PITCH_SEMITONES);
        assert_eq!(c.formant_scale, MAX_FORMANT_SCALE);
        assert_eq!(c.eq_low_db, MAX_EQ_LOW_DB);
        assert_eq!(c.eq_presence_db, MIN_EQ_PRESENCE_DB);
        assert_eq!(c.eq_high_db, MAX_EQ_HIGH_DB);
        assert_eq!(c.breath_db, MIN_BREATH_DB);
        assert_eq!(c.pause_scale, MAX_PAUSE_SCALE);
        let nonfinite = StyleConfig {
            pitch_semitones: f32::NAN,
            formant_scale: f32::INFINITY,
            eq_low_db: f32::NEG_INFINITY,
            eq_presence_db: f32::NAN,
            eq_high_db: f32::NAN,
            breath_db: f32::NAN,
            pause_scale: -3.0,
        };
        let n = nonfinite.clamped();
        assert_eq!(n, StyleConfig::default());
    }

    #[test]
    fn pack_presets_parse_override_and_add() {
        let text = "\
# pack personas
[personas.warm]
pitch_semitones = -1.0
formant_scale = 0.97
eq_low_db = 2.5
eq_presence_db = -1.5
eq_high_db = -2.0
breath_db = -18.0
pause_scale = 1.1

[personas.\"crystal\"]
formant_scale = 1.05
eq_high_db = 2.5
breath_db = 0
";
        let table = PresetTable::parse(text).unwrap();
        let warm = table.resolve("warm").unwrap();
        assert_eq!(warm.pitch_semitones, -1.0);
        assert_eq!(warm.formant_scale, 0.97);
        assert_eq!(warm.eq_low_db, 2.5);
        assert_eq!(warm.eq_presence_db, -1.5);
        assert_eq!(warm.eq_high_db, -2.0);
        assert_eq!(warm.breath_db, -18.0);
        assert_eq!(warm.pause_scale, 1.1);
        let crystal = table.resolve("crystal").unwrap();
        assert_eq!(crystal.formant_scale, 1.05);
        assert_eq!(crystal.breath_db, 0.0);
        assert!(table.names().contains(&"crystal".to_string()));
        assert_eq!(table.names().len(), 13);
        // Unspecified fields fall back to neutral.
        assert_eq!(
            table.resolve("bright").unwrap(),
            PresetTable::default().resolve("bright").unwrap()
        );
    }

    #[test]
    fn pack_presets_validation_rejects_bad_values() {
        let cases = [
            "[other.x]\nformant_scale = 1.0\n",
            "formant_scale = 1.0\n",
            "[personas.bad]\nunknown_key = 1.0\n",
            "[personas.bad]\nformant_scale = 1.5\n",
            "[personas.bad]\nformant_scale = 0.5\n",
            "[personas.bad]\nformant_scale = 1.0\nformant_scale = 1.0\n",
            "[personas.bad]\nbreath_db = -5.0\n",
            "[personas.bad]\nbreath_db = -40.0\n",
            "[personas.bad]\npause_scale = 2.0\n",
            "[personas.bad]\npitch_semitones = 20.0\n",
            "[personas.bad]\neq_low_db = 4.0\n",
            "[personas.bad]\neq_presence_db = 3.0\n",
            "[personas.bad]\neq_high_db = -4.0\n",
            "[personas.bad]\nformant_scale = nope\n",
            "[personas.bad]\nformant_scale = NaN\n",
            "[personas.a]\n[p]\n",
            "[personas.a]\n[personas.a]\n",
            "[personas.]\nformant_scale = 1.0\n",
        ];
        for case in cases {
            assert!(
                PresetTable::parse(case).is_err(),
                "expected error for {case:?}"
            );
        }
        // Missing file uses built-ins; malformed file is reported with path.
        let dir = std::env::temp_dir().join(format!("zarya-preset-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(PresetTable::load_pack(&dir).unwrap().names().len(), 12);
        std::fs::write(
            dir.join("presets.toml"),
            "[personas.x]\nformant_scale = 9\n",
        )
        .unwrap();
        let err = PresetTable::load_pack(&dir).unwrap_err();
        assert!(err.contains("presets.toml"));
        assert!(err.contains("line 2") || err.contains("outside"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fft_roundtrip() {
        let plan = FftPlan::new(512);
        let mut buf: Vec<Cx> = (0..512)
            .map(|i| Cx {
                re: (0.3 * (i as f32 * 0.17).sin()),
                im: (0.2 * (i as f32 * 0.11).cos()),
            })
            .collect();
        let orig = buf.clone();
        plan.transform(&mut buf, false);
        plan.transform(&mut buf, true);
        for (a, b) in buf.iter().zip(&orig) {
            assert!((a.re - b.re).abs() < 1e-4 && (a.im - b.im).abs() < 1e-4);
        }
    }

    #[test]
    fn formant_warp_preserves_length_and_changes_spectrum() {
        let sr = 22050u32;
        let n = 8192usize;
        // Vowel-like harmonic series with resonances near 650 and 1500 Hz.
        let mut sig = vec![0i16; n];
        for i in 0..n {
            let t = i as f32 / sr as f32;
            let mut v = 0.0f32;
            for h in 1..=28 {
                let f = 100.0 * h as f32;
                let env = (-((f - 650.0) / 260.0).powi(2)).exp()
                    + 0.7 * (-((f - 1500.0) / 360.0).powi(2)).exp()
                    + 0.15;
                v += env * (2.0 * PI * f * t).sin();
            }
            sig[i] = (v * 1400.0).round().clamp(-32768.0, 32767.0) as i16;
        }
        let mut up = sig.clone();
        let mut down = sig.clone();
        formant_warp(&mut up, sr, 1.08);
        formant_warp(&mut down, sr, 0.92);
        assert_eq!(up.len(), sig.len());
        assert_eq!(down.len(), sig.len());
        assert!(up.iter().all(|&v| v > i16::MIN && v < i16::MAX));
        assert_ne!(up, sig);
        assert_ne!(down, sig);
        assert_ne!(up, down);
        // High-band energy (1.2..3 kHz) rises when formants are raised.
        let high_energy = |x: &[i16]| -> f64 {
            let mut acc = 0f64;
            let plan = FftPlan::new(512);
            for frame in x.chunks_exact(512).take(8) {
                let mut buf: Vec<Cx> = frame
                    .iter()
                    .enumerate()
                    .map(|(i, &s)| Cx {
                        re: (s as f32 / 32768.0)
                            * (0.5 - 0.5 * (2.0 * PI * i as f32 / 512.0).cos()),
                        im: 0.0,
                    })
                    .collect();
                plan.transform(&mut buf, false);
                for (k, c) in buf.iter().enumerate().skip(28).take(42) {
                    let _ = k;
                    acc += ((c.re * c.re + c.im * c.im) as f64).sqrt();
                }
            }
            acc
        };
        assert!(
            high_energy(&up) > high_energy(&sig),
            "up {} vs neutral {}",
            high_energy(&up),
            high_energy(&sig)
        );
        assert!(
            high_energy(&down) < high_energy(&sig),
            "down {} vs neutral {}",
            high_energy(&down),
            high_energy(&sig)
        );
    }

    #[test]
    fn biquad_eq_changes_expected_bands() {
        let sr = 22050.0f32;
        let n = 4096usize;
        let filter = |freq: f32, cfg: StyleConfig| -> f32 {
            let mut buf = sine(n, freq, sr, 0.25);
            let before = rms_i16(&buf[512..]);
            apply_eq(&mut buf, sr as u32, &cfg);
            rms_i16(&buf[512..]) / before
        };
        let mut low_cfg = StyleConfig::default();
        low_cfg.eq_low_db = 3.0;
        let mut high_cfg = StyleConfig::default();
        high_cfg.eq_high_db = 3.0;
        let mut pres_cfg = StyleConfig::default();
        pres_cfg.eq_presence_db = 2.5;
        assert!(filter(120.0, low_cfg.clone()) > 1.3);
        assert!(filter(200.0, pres_cfg.clone()).abs() < 1.05);
        assert!(filter(3000.0, low_cfg.clone()) < 1.05);
        assert!(filter(3000.0, pres_cfg.clone()) > 1.25);
        assert!(filter(120.0, pres_cfg) < 1.05);
        assert!(filter(8000.0, high_cfg.clone()) > 1.25);
        assert!(filter(150.0, high_cfg) < 1.05);
        // Neutral EQ is an exact bypass.
        let orig = sine(n, 440.0, sr, 0.25);
        let mut copy = orig.clone();
        apply_eq(&mut copy, sr as u32, &StyleConfig::default());
        assert_eq!(copy, orig);
    }

    #[test]
    fn breath_is_deterministic_bounded_and_silent_in_silence() {
        let sr = 22050u32;
        let mut buf = vec![0i16; 22050];
        for i in 0..11025 {
            let t = i as f32 / sr as f32;
            let env = (PI * i as f32 / 11025.0).sin();
            buf[i] = (8000.0 * env * (2.0 * PI * 205.0 * t).sin()) as i16;
        }
        let mut a = buf.clone();
        let mut b = buf.clone();
        mix_breath(&mut a, sr, -18.0, 0x1234_abcd);
        mix_breath(&mut b, sr, -18.0, 0x1234_abcd);
        assert_eq!(a, b);
        let mut c = buf.clone();
        mix_breath(&mut c, sr, -18.0, 0x1234_abce);
        assert_ne!(a, c);
        assert_ne!(a, buf);
        let residual: Vec<i16> = a
            .iter()
            .zip(&buf)
            .map(|(&x, &y)| (x as i32 - y as i32) as i16)
            .collect();
        let rel = 20.0 * (rms_i16(&residual) / rms_i16(&buf)).log10();
        assert!(rel > -24.0 && rel < -13.0, "breath rel {rel:.2} dB");
        // Tail after the voiced burst (longer than the release) stays quiet.
        let tail_rms = rms_i16(&residual[19000..]);
        assert!(tail_rms < rms_i16(&residual) * 0.5);
        // Disabled breath is an exact no-op.
        let mut off = buf.clone();
        mix_breath(&mut off, sr, 0.0, 1);
        assert_eq!(off, buf);
    }

    #[test]
    fn isolated_gain_evens_out_vowels_without_pushing_transients_into_the_limiter() {
        let soft = [2300; 441];
        let loud = [9600; 441];
        let quiet_gain = isolated_gain(&soft, active_level(&soft, 22050));
        let loud_gain = isolated_gain(&loud, active_level(&loud, 22050));
        assert!(quiet_gain > 1.6 && quiet_gain <= 1.9);
        assert!((2300.0 * quiet_gain - 9600.0 * loud_gain).abs() < 850.0);
        let mut attack = soft;
        attack[0] = i16::MIN;
        let gain = isolated_gain(&attack, active_level(&attack, 22050));
        assert!(gain <= 1.35);
        assert!(isolated_gain(&[], 0.0).is_finite());
    }

    #[test]
    fn speech_output_has_a_symmetric_soft_knee_and_preserves_quiet_sounds() {
        let mut ramp = [0, 1, 200, 4000, 7799, 7800, 7801, 8500, 11000, 13000, 16000];
        let mut inverted = ramp.map(|s| -s);
        // Measure the static transfer curve with independent steady tones.
        // Samples from one cycle intentionally share the same peak gain.
        for sample in ramp.iter_mut().chain(inverted.iter_mut()) {
            let mut steady = [*sample; 256];
            speech_output(&mut steady, 2.0, 22050);
            *sample = steady[128];
        }
        assert_eq!(&ramp[..7], &[0, 2, 400, 8000, 15598, 15600, 15602]);
        assert!(ramp.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(inverted, ramp.map(|s| -s));
        let mut loud = [i16::MIN, i16::MAX, 0];
        speech_output(&mut loud, 8.0, 22050);
        assert!(loud.iter().all(|s| f32::from(*s).abs() <= OUTPUT_PEAK));
        assert!(loud[0] < 0 && loud[1] > 0 && loud[2] == 0);
    }

    #[test]
    fn speech_output_preserves_crest_ratio_and_recovers_after_a_loud_cycle() {
        let mut buf = vec![1000; 3200];
        buf[160..240].copy_from_slice(&[8000, -16000, 4000, 0].repeat(20));
        speech_output(&mut buf, 2.0, 16000);
        assert_eq!(buf[0], 2000);
        assert!(buf.iter().all(|x| x.unsigned_abs() <= 21000));
        for cycle in buf[160..240].chunks_exact(4) {
            assert!((cycle[0] * 2 + cycle[1]).abs() <= 1);
            assert!((cycle[2] * 2 - cycle[0]).abs() <= 1);
            assert_eq!(cycle[3], 0);
        }
        assert!(buf[240] < buf[320] && buf[320] < 2000);
        assert_eq!(buf.last(), Some(&2000));
    }

    #[test]
    fn output_stage_soft_limits_without_hard_clipping() {
        let mut buf = vec![-32768i16, 32767, -30000, 25000, 1000, -1000];
        apply_output(&mut buf, 2.0, 0.0);
        assert!(buf.iter().all(|&s| s > -32768 && s < 32767));
        let peak = buf.iter().map(|&s| (s as i32).abs()).max().unwrap();
        assert_eq!(peak, OUTPUT_PEAK as i32);
        assert_eq!(buf[2], -21973);
        // Neutral path leaves normal-level samples unchanged.
        let orig = vec![100i16, -200, 3000, -12000];
        let mut neutral = orig.clone();
        apply_output(&mut neutral, 1.0, 0.0);
        assert_eq!(neutral, orig);
        // Volume zero mutes.
        let mut muted = orig.clone();
        apply_output(&mut muted, 0.0, 0.0);
        assert!(muted.iter().all(|&s| s == 0));
    }

    #[test]
    fn small_overloads_do_not_pump_between_voice_periods() {
        let mut input = vec![12000.0; 2205];
        input[220] = 25200.0;
        input[330] = 25200.0;
        let mut out = vec![0; input.len()];
        write_pcm(&mut input, &mut out, 22050, OUTPUT_PEAK);
        assert_eq!(out[220], 24000);
        assert_eq!(out[330], 24000);
        assert!(out[221..330].iter().all(|&v| (11400..11700).contains(&v)));
        assert_eq!(out[2204], 12000);
    }

    #[test]
    fn peak_control_preserves_cycles_and_recovers_level() {
        let mut samples = vec![2000; 11025];
        samples[1000] = 16000;
        samples[1001] = 20000;
        samples[1002] = 16000;
        apply_output(&mut samples, 2.0, 0.0);
        assert_eq!(samples[1001], 24000);
        assert!((samples[1000] - 19200).abs() < 300);
        assert!((samples[1002] - 19200).abs() < 300);
        assert!(samples[999] < 3000 && samples[1003] < 3000);
        assert_eq!(samples[0], 4000);
        assert_eq!(samples[11024], 4000);
    }

    #[test]
    fn full_style_chain_is_deterministic_and_finite() {
        let sr = 22050u32;
        let n = 4410usize;
        let buf: Vec<i16> = (0..n)
            .map(|i| {
                let t = i as f32 / sr as f32;
                ((180.0 * (2.0 * PI * 205.0 * t).sin()
                    + 70.0 * (2.0 * PI * 615.0 * t).sin()
                    + 30.0 * (2.0 * PI * 1435.0 * t).sin())
                    * 120.0) as i16
            })
            .collect();
        let cfg = PresetTable::default().resolve("warmbreath").unwrap();
        let run = |mut input: Vec<i16>| -> Vec<i16> {
            formant_warp(&mut input, sr, cfg.formant_scale);
            mix_breath(&mut input, sr, cfg.breath_db, 7);
            apply_eq(&mut input, sr, &cfg);
            apply_output(&mut input, 1.0, 0.0);
            input
        };
        let a = run(buf.clone());
        let b = run(buf);
        assert_eq!(a, b);
        assert!(a.iter().all(|&s| s > -32768 && s < 32767));
    }
}
