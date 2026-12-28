use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use zarya_tts::style;
use zarya_tts::{SynthEngine, SynthError, SynthParams};

fn pack_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ZARYA_TEST_PACK") {
        let p = PathBuf::from(p);
        if p.join("meta.tsv").is_file() {
            return Some(p);
        }
    }
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("voices/sonya");
    if local.join("meta.tsv").is_file() {
        return Some(local);
    }
    eprintln!("skipping preset engine test: set ZARYA_TEST_PACK");
    None
}

fn engine() -> Option<SynthEngine> {
    let dir = pack_dir()?;
    Some(SynthEngine::open(&dir).expect("open pack"))
}

const TEXT: &str = "Сегодня хорошая погода, и мы пойдём гулять в парк после работы.";
const PACKED_TEXT: &str =
    "Привет. Как дела? Сегодня хорошая погода, и мы пойдём гулять в парк после работы.";

fn peak(x: &[i16]) -> i32 {
    x.iter().map(|&v| (v as i32).abs()).max().unwrap_or(0)
}

fn rms(x: &[i16]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
}

fn fft512(re: &mut [f32; 512], im: &mut [f32; 512]) {
    let n = 512usize;
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let ang = -2.0 * std::f64::consts::PI / len as f64;
        let wl = (ang.cos(), ang.sin());
        let half = len / 2;
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0f64;
            let mut wi = 0.0f64;
            for k in 0..half {
                let i0 = start + k;
                let i1 = i0 + half;
                let ur = re[i0] as f64;
                let ui = im[i0] as f64;
                let vr = re[i1] as f64 * wr - im[i1] as f64 * wi;
                let vi = re[i1] as f64 * wi + im[i1] as f64 * wr;
                re[i0] = (ur + vr) as f32;
                im[i0] = (ui + vi) as f32;
                re[i1] = (ur - vr) as f32;
                im[i1] = (ui - vi) as f32;
                let nwr = wr * wl.0 - wi * wl.1;
                let nwi = wr * wl.1 + wi * wl.0;
                wr = nwr;
                wi = nwi;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Long-term average power in dB for a frequency band using Hann-windowed
/// 512-point frames.
fn band_db(x: &[i16], sr: u32, lo: f32, hi: f32) -> f64 {
    let win: Vec<f32> = (0..512)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / 512.0).cos())
        .collect();
    let mut acc = 0f64;
    let mut frames = 0usize;
    let mut st = 0usize;
    while st + 512 <= x.len() {
        let mut re = [0f32; 512];
        let mut im = [0f32; 512];
        for i in 0..512 {
            re[i] = x[st + i] as f32 * win[i];
        }
        fft512(&mut re, &mut im);
        for k in 1..=256 {
            let f = k as f32 * sr as f32 / 512.0;
            if f >= lo && f <= hi {
                acc += (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
            }
        }
        frames += 1;
        st += 256;
    }
    10.0 * (acc / frames.max(1) as f64 + 1e-12).log10()
}

fn spectral_centroid(x: &[i16], sr: u32) -> f64 {
    let win: Vec<f32> = (0..512)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / 512.0).cos())
        .collect();
    let mut num = 0f64;
    let mut den = 0f64;
    let mut st = 0usize;
    while st + 512 <= x.len() {
        let mut re = [0f32; 512];
        let mut im = [0f32; 512];
        for i in 0..512 {
            re[i] = x[st + i] as f32 * win[i];
        }
        fft512(&mut re, &mut im);
        for k in 2..=256 {
            let f = k as f32 * sr as f32 / 512.0;
            let p = (re[k] as f64) * (re[k] as f64) + (im[k] as f64) * (im[k] as f64);
            num += f as f64 * p;
            den += p;
        }
        st += 256;
    }
    num / den.max(1e-12)
}

fn f0_median(x: &[i16], sr: u32) -> f64 {
    let n = x.len() / 4;
    let y: Vec<f64> = (0..n)
        .map(|i| {
            (x[4 * i] as f64 + x[4 * i + 1] as f64 + x[4 * i + 2] as f64 + x[4 * i + 3] as f64)
                * 0.25
        })
        .collect();
    let fs = sr as f64 / 4.0;
    let win = 256usize;
    let hop = 128usize;
    let lag_min = (fs / 400.0).floor() as usize;
    let lag_max = (fs / 100.0).ceil() as usize;
    if y.len() < win {
        return 0.0;
    }
    let global = rms(x).max(1.0);
    let mut vals: Vec<f64> = Vec::new();
    let mut st = 0usize;
    while st + win <= y.len() {
        let seg = &y[st..st + win];
        let mu = seg.iter().sum::<f64>() / win as f64;
        let s: Vec<f64> = seg.iter().map(|v| v - mu).collect();
        let e0 = s.iter().map(|v| v * v).sum::<f64>() + 1e-9;
        if e0 > 1e-6 * global * global * 100.0 + 4.0 {
            let mut best_lag = 0usize;
            let mut best = -1.0f64;
            for lag in lag_min..lag_max.min(win - 8) {
                let mut c = 0f64;
                for i in 0..(win - lag) {
                    c += s[i] * s[i + lag];
                }
                c /= e0;
                if c > best {
                    best = c;
                    best_lag = lag;
                }
            }
            if best_lag > 0 && best > 0.30 {
                vals.push(fs / best_lag as f64);
            }
        }
        st += hop;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    vals.get(vals.len() / 2).copied().unwrap_or(0.0)
}

fn synth_with(eng: &SynthEngine, text: &str, params: SynthParams) -> Vec<i16> {
    eng.synthesize_vec(text, &params).expect("synthesis")
}

#[test]
fn presets_render_clean_deterministic_and_change_output() {
    let Some(eng) = engine() else {
        return;
    };
    let base_params = SynthParams::default();
    let neutral = synth_with(&eng, TEXT, base_params.clone());
    assert!(neutral.len() > 40000);
    assert!(peak(&neutral) < 32767);

    // Built-ins are exposed by the engine in canonical order.
    let names = eng.preset_names();
    let expected: Vec<String> = style::DEFAULT_PRESET_NAMES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    assert_eq!(names, expected);

    for name in style::DEFAULT_PRESET_NAMES {
        let params = SynthParams {
            preset: name.to_string(),
            ..base_params.clone()
        };
        let pcm = synth_with(&eng, TEXT, params.clone());
        assert!(pcm.len() > 40000, "{name}: too short");
        let p = peak(&pcm);
        assert!(p > 1000 && p <= 24000, "{name}: peak {p}");
        if name == "neutral" {
            assert_eq!(pcm, neutral, "neutral preset differs from default");
        } else {
            assert_ne!(pcm, neutral, "{name}: output equals neutral");
        }
        // Deterministic repeat.
        let again = synth_with(&eng, TEXT, params);
        assert_eq!(pcm, again, "{name}: non-deterministic");
    }

    // Aliases resolve to byte-identical preset output.
    for (alias, canonical) in [
        ("none", "neutral"),
        ("smooth", "velvet"),
        ("youthful", "young"),
        ("warm+breath", "warmbreath"),
        ("soft-low", "softlow"),
    ] {
        let alias_pcm = synth_with(
            &eng,
            TEXT,
            SynthParams {
                preset: alias.to_string(),
                ..base_params.clone()
            },
        );
        let canonical_pcm = synth_with(
            &eng,
            TEXT,
            SynthParams {
                preset: canonical.to_string(),
                ..base_params.clone()
            },
        );
        assert_eq!(alias_pcm, canonical_pcm, "{alias} != {canonical}");
    }

    // Persona is an alias used when preset is empty; preset wins when both
    // are set.
    let warm = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "warm".to_string(),
            ..base_params.clone()
        },
    );
    let persona_warm = synth_with(
        &eng,
        TEXT,
        SynthParams {
            persona: "warm".to_string(),
            ..base_params.clone()
        },
    );
    assert_eq!(persona_warm, warm);
    let preset_wins = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "neutral".to_string(),
            persona: "warm".to_string(),
            ..base_params.clone()
        },
    );
    assert_eq!(preset_wins, neutral);

    // Invalid preset fails listing the available names.
    let err = eng
        .synthesize_vec(
            TEXT,
            &SynthParams {
                preset: "nope".to_string(),
                ..base_params.clone()
            },
        )
        .unwrap_err();
    assert!(matches!(err, SynthError::Invalid(_)), "{err}");
    let msg = err.to_string();
    assert!(msg.contains("unknown preset 'nope'"), "{msg}");
    assert!(msg.contains("neutral, warm, bright"), "{msg}");
}

#[test]
fn preset_controls_have_objective_effects() {
    let Some(eng) = engine() else {
        return;
    };
    let sr = eng.sample_rate();
    // Measure the filters below the threshold of the output peak controller.
    let base = SynthParams {
        volume: 0.4,
        ..SynthParams::default()
    };
    let neutral = synth_with(&eng, TEXT, base.clone());
    let neutral_low = band_db(&neutral, sr, 80.0, 250.0);
    let neutral_pres = band_db(&neutral, sr, 1800.0, 4200.0);
    let neutral_high = band_db(&neutral, sr, 5000.0, 8000.0);
    let neutral_f0 = f0_median(&neutral, sr);
    let neutral_centroid = spectral_centroid(&neutral, sr);
    assert!(neutral_f0 > 150.0 && neutral_f0 < 280.0, "f0 {neutral_f0}");

    // Direct pitch offset: -5 st and +5 st around the base contour.
    let up = synth_with(
        &eng,
        TEXT,
        SynthParams {
            pitch_semitones: 5.0,
            ..base.clone()
        },
    );
    let down = synth_with(
        &eng,
        TEXT,
        SynthParams {
            pitch_semitones: -5.0,
            ..base.clone()
        },
    );
    let f_up = f0_median(&up, sr);
    let f_down = f0_median(&down, sr);
    assert!(f_up > neutral_f0 * 1.25, "up f0 {f_up} vs {neutral_f0}");
    assert!(
        f_down < neutral_f0 * 0.85,
        "down f0 {f_down} vs {neutral_f0}"
    );
    assert_eq!(up.len(), neutral.len());
    assert_eq!(down.len(), neutral.len());

    // Preset pitch offsets (young higher vs deep lower).
    let young = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "young".to_string(),
            ..base.clone()
        },
    );
    let deep = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "deep".to_string(),
            ..base.clone()
        },
    );
    let f_young = f0_median(&young, sr);
    let f_deep = f0_median(&deep, sr);
    assert!(
        f_young > f_deep * 1.02,
        "young f0 {f_young} vs deep {f_deep}"
    );

    // Direct formant warp shifts the spectral centroid up/down.
    let bright_formant = synth_with(
        &eng,
        TEXT,
        SynthParams {
            formant_scale: 1.08,
            ..base.clone()
        },
    );
    let dark_formant = synth_with(
        &eng,
        TEXT,
        SynthParams {
            formant_scale: 0.92,
            ..base.clone()
        },
    );
    let c_hi = spectral_centroid(&bright_formant, sr);
    let c_lo = spectral_centroid(&dark_formant, sr);
    assert!(
        c_hi > neutral_centroid * 1.04 && c_lo < neutral_centroid * 0.94,
        "centroid hi {c_hi} neutral {neutral_centroid} lo {c_lo}"
    );

    // Direct EQ controls affect their target bands.
    let eq_low = synth_with(
        &eng,
        TEXT,
        SynthParams {
            eq_low_db: 3.0,
            ..base.clone()
        },
    );
    assert!(
        band_db(&eq_low, sr, 80.0, 250.0) > neutral_low + 1.0,
        "low shelf"
    );
    let eq_pres = synth_with(
        &eng,
        TEXT,
        SynthParams {
            eq_presence_db: 2.5,
            ..base.clone()
        },
    );
    assert!(
        band_db(&eq_pres, sr, 1800.0, 4200.0) > neutral_pres + 1.0,
        "presence peak"
    );
    let eq_high = synth_with(
        &eng,
        TEXT,
        SynthParams {
            eq_high_db: 3.0,
            ..base.clone()
        },
    );
    assert!(
        band_db(&eq_high, sr, 5000.0, 8000.0) > neutral_high + 1.5,
        "high shelf"
    );

    // Breath noise raises the aspiration band monotonically with level and
    // stays close to the requested dB relative to voiced RMS.
    let mut prev_high = neutral_high;
    let mut prev_residual_rel = -200.0;
    for db in [-28.0f32, -20.0, -14.0] {
        let breath = synth_with(
            &eng,
            TEXT,
            SynthParams {
                breath_db: db,
                ..base.clone()
            },
        );
        assert_eq!(breath.len(), neutral.len());
        let high = band_db(&breath, sr, 5000.0, 8000.0);
        assert!(high > prev_high, "breath {db} high {high} <= {prev_high}");
        prev_high = high;
        let residual: Vec<i16> = breath
            .iter()
            .zip(&neutral)
            .map(|(&a, &b)| ((a as i32 - b as i32).clamp(-32768, 32767)) as i16)
            .collect();
        let rel_db = 20.0 * (rms(&residual) / rms(&neutral)).log10();
        assert!(
            rel_db > db as f64 - 4.0 && rel_db < db as f64 + 4.0,
            "breath {db} residual {rel_db:.2} dB"
        );
        assert!(rel_db > prev_residual_rel);
        prev_residual_rel = rel_db;
    }

    // Named presets carry the expected spectral character and differ from
    // neutral in objective measurements.
    let warm = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "warm".to_string(),
            ..base.clone()
        },
    );
    let bright = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "bright".to_string(),
            ..base.clone()
        },
    );
    let whisper = synth_with(
        &eng,
        TEXT,
        SynthParams {
            preset: "whisper".to_string(),
            ..base.clone()
        },
    );
    assert!(
        band_db(&warm, sr, 80.0, 250.0) > neutral_low + 0.5,
        "warm low"
    );
    assert!(
        band_db(&bright, sr, 5000.0, 8000.0) > neutral_high + 1.2,
        "bright high"
    );
    assert!(
        band_db(&whisper, sr, 5000.0, 8000.0) > neutral_high + 3.0,
        "whisper breath"
    );
    // All presets keep peaks below full scale (soft limiter).
    for name in style::DEFAULT_PRESET_NAMES {
        let pcm = synth_with(
            &eng,
            TEXT,
            SynthParams {
                preset: name.to_string(),
                ..base.clone()
            },
        );
        let p = peak(&pcm);
        assert!(p <= 24000, "{name}: peak {p}");
    }
}

#[test]
fn pause_scale_scales_pauses_only() {
    let Some(eng) = engine() else {
        return;
    };
    let text = PACKED_TEXT;
    let base = SynthParams::default();
    let normal = synth_with(&eng, text, base.clone());
    let slow = synth_with(
        &eng,
        text,
        SynthParams {
            pause_scale: 1.5,
            ..base.clone()
        },
    );
    let fast = synth_with(
        &eng,
        text,
        SynthParams {
            pause_scale: 0.5,
            ..base.clone()
        },
    );
    assert!(
        slow.len() > normal.len() + 5000,
        "slow {} normal {}",
        slow.len(),
        normal.len()
    );
    assert!(
        fast.len() + 5000 < normal.len(),
        "fast {} normal {}",
        fast.len(),
        normal.len()
    );
    // Preset pause scales also change duration in the expected direction.
    let softlow = synth_with(
        &eng,
        text,
        SynthParams {
            preset: "softlow".to_string(),
            ..base.clone()
        },
    );
    let bright = synth_with(
        &eng,
        text,
        SynthParams {
            preset: "bright".to_string(),
            ..base.clone()
        },
    );
    assert!(
        softlow.len() > normal.len(),
        "softlow len {} normal {}",
        softlow.len(),
        normal.len()
    );
    assert!(
        bright.len() < normal.len(),
        "bright len {} normal {}",
        bright.len(),
        normal.len()
    );
}

#[test]
fn preset_streaming_cancel_and_parallel_equivalence() {
    let Some(eng) = engine() else {
        return;
    };
    let mut p = SynthParams::low_latency();
    p.preset = "warm".to_string();
    p.chunk_samples = 256;
    let text = "Привет, как дела? Сегодня хорошая погода, и мы пойдём гулять в парк после работы.";
    let full = eng.synthesize_vec(text, &p).unwrap();
    let mut parts = Vec::new();
    let mut sizes = Vec::new();
    let t0 = Instant::now();
    let mut first_ms = None;
    eng.synthesize_with(text, &p, None, |chunk| {
        if first_ms.is_none() {
            first_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
        }
        sizes.push(chunk.len());
        parts.extend_from_slice(chunk);
        true
    })
    .unwrap();
    assert_eq!(full, parts);
    assert!(sizes.iter().take(sizes.len() - 1).all(|&n| n == 256));
    let first = first_ms.unwrap();
    assert!(first < 50.0, "preset first callback {first:.2} ms");

    // Callback-return cancellation after one chunk.
    let mut calls = 0usize;
    let err = eng
        .synthesize_with(text, &p, None, |_| {
            calls += 1;
            false
        })
        .unwrap_err();
    assert!(matches!(err, SynthError::Cancelled));
    assert_eq!(calls, 1);

    // Concurrent cancellation flag observed at a phrase/chunk boundary.
    let flag = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel::<()>();
    let result = std::thread::scope(|s| {
        let h = s.spawn(|| {
            eng.synthesize_with(text, &p, Some(&flag), |_| {
                let _ = tx.send(());
                true
            })
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("first callback");
        flag.store(true, Ordering::Relaxed);
        h.join().unwrap()
    });
    assert!(matches!(result, Err(SynthError::Cancelled)));

    // Deterministic parallel synthesis matches sequential output with style.
    for preset in ["whisper", "deep", "softlow"] {
        let seq_params = SynthParams {
            preset: preset.to_string(),
            jobs: 1,
            ..SynthParams::default()
        };
        let par_params = SynthParams {
            jobs: 3,
            ..seq_params.clone()
        };
        let seq = eng.synthesize_vec(PACKED_TEXT, &seq_params).unwrap();
        let par = eng.synthesize_parallel(PACKED_TEXT, &par_params).unwrap();
        assert_eq!(seq, par, "{preset}: parallel differs from sequential");
    }
}

#[cfg(unix)]
#[test]
fn pack_presets_override_validate_and_fail_open() {
    let Some(src) = pack_dir() else {
        return;
    };
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().join(format!("zarya-pack-presets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["meta.tsv", "unitdb.dat", "samples.pcm"] {
        symlink(src.join(file), dir.join(file)).unwrap();
    }
    std::fs::write(
        dir.join("presets.toml"),
        "[personas.warm]\n\
         pitch_semitones = -1.0\n\
         formant_scale = 0.97\n\
         eq_low_db = 2.5\n\
         eq_presence_db = -1.5\n\
         eq_high_db = -2.0\n\
         breath_db = -18.0\n\
         pause_scale = 1.1\n\
         \n\
         [personas.crystal]\n\
         formant_scale = 1.06\n\
         eq_high_db = 2.5\n",
    )
    .unwrap();
    let eng = SynthEngine::open(&dir).expect("open pack with presets.toml");
    let names = eng.preset_names();
    assert!(names.contains(&"crystal".to_string()));
    assert_eq!(names.len(), 13);
    let base = SynthParams::default();
    let neutral = synth_with(&eng, "Привет", base.clone());
    let custom = synth_with(
        &eng,
        "Привет",
        SynthParams {
            preset: "crystal".to_string(),
            ..base.clone()
        },
    );
    assert_ne!(custom, neutral);
    assert!(peak(&custom) < 32767);
    // Pack override replaces the built-in warm configuration.
    let warm = synth_with(
        &eng,
        "Привет",
        SynthParams {
            preset: "warm".to_string(),
            ..base.clone()
        },
    );
    let resolved = eng.resolve_style(&SynthParams {
        preset: "warm".to_string(),
        ..base.clone()
    });
    assert_eq!(resolved.unwrap().pitch_semitones, -1.0);
    assert!(!warm.is_empty());

    // Invalid persona value fails pack validation on open.
    std::fs::write(
        dir.join("presets.toml"),
        "[personas.bad]\nformant_scale = 1.5\n",
    )
    .unwrap();
    let err = SynthEngine::open(&dir).err().expect("invalid pack presets");
    let msg = err.to_string();
    assert!(msg.contains("presets.toml"), "{msg}");
    assert!(msg.contains("formant_scale"), "{msg}");
    let _ = std::fs::remove_dir_all(&dir);
}
