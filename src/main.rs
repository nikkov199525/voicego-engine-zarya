//! zarya-tts — command-line frontend for the Zarya synthesis engine.
use std::env;
use std::fs::File;
use std::io::Write;
use std::process::ExitCode;
use std::time::Instant;

use zarya_tts::g2p;
use zarya_tts::simd;
use zarya_tts::style;
use zarya_tts::synth::{SynthEngine, SynthError, SynthParams};

fn write_wav(path: &str, samples: &[i16], sr: u32) -> Result<(), String> {
    let data_len = samples
        .len()
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or("PCM is too large for RIFF/WAV")?;
    let mut f = File::create(path).map_err(|e| format!("create {path}: {e}"))?;
    f.write_all(b"RIFF").map_err(|e| e.to_string())?;
    f.write_all(&(36 + data_len).to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(b"WAVEfmt ").map_err(|e| e.to_string())?;
    f.write_all(&16u32.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&1u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&1u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&sr.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&(sr * 2).to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&2u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&16u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(b"data").map_err(|e| e.to_string())?;
    f.write_all(&data_len.to_le_bytes())
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&bytes).map_err(|e| e.to_string())?;
    Ok(())
}

fn cli_dictionary(pack: Option<&str>, dict_path: Option<&str>) -> Result<g2p::Dictionary, String> {
    let mut dict = g2p::builtin_dictionary();
    if let Some(pack) = pack {
        dict.merge_pack_stress(std::path::Path::new(pack))?;
    }
    if let Ok(path) = std::env::var("ZARYA_DICT_DIR") {
        if !path.is_empty() {
            dict.load_file(std::path::Path::new(&path))?;
        }
    }
    if let Some(path) = dict_path.filter(|p| !p.is_empty()) {
        dict.load_file(std::path::Path::new(path))?;
    }
    Ok(dict)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let mut text = String::new();
    let mut text_file: Option<String> = None;
    let mut out: Option<String> = None;
    let mut pack: Option<String> = None;
    let mut params = SynthParams::default();
    let mut print_phon = false;
    let mut spell = false;
    let mut dump_plan = false;
    let mut list_presets = false;
    let mut stream_report = false;
    let mut cancel_chunks: Option<usize> = None;
    let mut jobs = 1usize;
    let mut i = 1usize;
    while i < args.len() {
        let flag = args[i].as_str();
        if matches!(
            flag,
            "--pack"
                | "--voice"
                | "-v"
                | "--text"
                | "-t"
                | "--text-file"
                | "--out"
                | "-o"
                | "--dict"
                | "--preset"
                | "--persona"
                | "--pitch-semitones"
                | "--formant"
                | "--eq-low"
                | "--eq-presence"
                | "--eq-high"
                | "--breath-db"
                | "--pause-scale"
                | "--rate"
                | "--pitch"
                | "--tone"
                | "--volume"
                | "--chunk"
                | "--jobs"
                | "--cancel-chunks"
        ) && i + 1 == args.len()
        {
            eprintln!("{flag} requires a value");
            return ExitCode::from(2);
        }
        if matches!(
            flag,
            "--pitch-semitones"
                | "--formant"
                | "--eq-low"
                | "--eq-presence"
                | "--eq-high"
                | "--breath-db"
                | "--pause-scale"
                | "--rate"
                | "--pitch"
                | "--tone"
                | "--volume"
        ) && !args[i + 1].parse::<f32>().is_ok_and(f32::is_finite)
        {
            eprintln!("invalid numerical value for {flag}: {}", args[i + 1]);
            return ExitCode::from(2);
        }
        if matches!(flag, "--chunk" | "--jobs" | "--cancel-chunks")
            && args[i + 1].parse::<usize>().is_err()
        {
            eprintln!("invalid integer value for {flag}: {}", args[i + 1]);
            return ExitCode::from(2);
        }
        match args[i].as_str() {
            "--pack" => {
                i += 1;
                pack = args.get(i).cloned();
            }
            "--voice" | "-v" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    params.voice = v.clone();
                }
            }
            "--text" | "-t" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    text = v.clone();
                }
            }
            "--text-file" => {
                i += 1;
                text_file = args.get(i).cloned();
            }
            "--out" | "-o" => {
                i += 1;
                out = args.get(i).cloned();
            }
            "--dict" => {
                i += 1;
                params.dict_path = args.get(i).cloned();
            }
            "--preset" => {
                i += 1;
                params.preset = args.get(i).cloned().unwrap_or_default();
            }
            "--persona" => {
                i += 1;
                params.persona = args.get(i).cloned().unwrap_or_default();
            }
            "--list-presets" => {
                list_presets = true;
            }
            "--pitch-semitones" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.pitch_semitones = v;
                    params.style_mask |= style::FLAG_PITCH_SEMITONES_SET;
                }
            }
            "--formant" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.formant_scale = v;
                    params.style_mask |= style::FLAG_FORMANT_SET;
                }
            }
            "--eq-low" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.eq_low_db = v;
                    params.style_mask |= style::FLAG_EQ_LOW_SET;
                }
            }
            "--eq-presence" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.eq_presence_db = v;
                    params.style_mask |= style::FLAG_EQ_PRESENCE_SET;
                }
            }
            "--eq-high" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.eq_high_db = v;
                    params.style_mask |= style::FLAG_EQ_HIGH_SET;
                }
            }
            "--breath-db" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.breath_db = v;
                    params.style_mask |= style::FLAG_BREATH_SET;
                }
            }
            "--pause-scale" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.pause_scale = v;
                    params.style_mask |= style::FLAG_PAUSE_SET;
                }
            }
            "--rate" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.rate = v;
                }
            }
            "--pitch" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.pitch = v;
                }
            }
            "--tone" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.tone = v;
                }
            }
            "--volume" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.volume = v;
                }
            }
            "--chunk" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    params.chunk_samples = v;
                }
            }
            "--jobs" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse().ok()) {
                    jobs = v;
                }
            }
            "--print-phones" => {
                print_phon = true;
            }
            "--spell" => {
                spell = true;
            }
            "--dump-plan" => {
                dump_plan = true;
            }
            "--stream" => {
                stream_report = true;
            }
            "--cancel-chunks" => {
                i += 1;
                cancel_chunks = args.get(i).and_then(|s| s.parse().ok());
            }
            "--simd" => {
                println!("simd backend: {}", simd::backend_name());
                return ExitCode::SUCCESS;
            }
            "--version" => {
                println!("zarya-tts {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("usage: zarya-tts --text TEXT|--text-file FILE [--out WAV] [--pack DIR] [--voice sonya] [--dict PATH] [--preset NAME|--persona NAME] [--list-presets] [--pitch-semitones ST] [--formant F] [--eq-low DB] [--eq-presence DB] [--eq-high DB] [--breath-db DB] [--pause-scale F] [--rate R] [--pitch P] [--tone T] [--volume V] [--chunk N] [--jobs N] [--stream] [--cancel-chunks N] [--print-phones] [--dump-plan] [--spell] [--simd] [--version]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    if list_presets {
        let names = match &pack {
            Some(p) => match SynthEngine::open(std::path::Path::new(p)) {
                Ok(e) => e.preset_names(),
                Err(e) => {
                    eprintln!("engine open failed: {e}");
                    return ExitCode::from(1);
                }
            },
            None => match SynthEngine::open_default() {
                Ok(e) => e.preset_names(),
                Err(_) => style::DEFAULT_PRESET_NAMES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            },
        };
        for name in names {
            println!("{name}");
        }
        return ExitCode::SUCCESS;
    }
    if text.is_empty() {
        if let Some(tf) = &text_file {
            match std::fs::read_to_string(tf) {
                Ok(s) => text = s,
                Err(e) => {
                    eprintln!("read {tf}: {e}");
                    return ExitCode::from(2);
                }
            }
        }
    }
    if text.is_empty() && !print_phon {
        eprintln!("no text provided");
        return ExitCode::from(2);
    }
    if spell {
        text = zarya_tts::characters::spell_text(&text);
    }
    if print_phon || dump_plan {
        let dict = match cli_dictionary(pack.as_deref(), params.dict_path.as_deref()) {
            Ok(dict) => dict,
            Err(error) => {
                eprintln!("dictionary error: {error}");
                return ExitCode::from(2);
            }
        };
        if print_phon {
            print!("{}", zarya_tts::synth::print_phones(&text, &dict));
        }
        if dump_plan {
            print!("{}", zarya_tts::synth::dump_plan(&text, &dict));
        }
        return ExitCode::SUCCESS;
    }
    let t_open = Instant::now();
    let engine = match pack {
        Some(p) => SynthEngine::open(std::path::Path::new(&p)),
        None => SynthEngine::open_default(),
    };
    let engine = match engine {
        Ok(e) => e,
        Err(e) => {
            eprintln!("engine open failed: {e}");
            return ExitCode::from(1);
        }
    };
    let init_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    params.jobs = jobs;
    let sr = engine.sample_rate();
    let t0 = Instant::now();
    let mut pcm: Vec<i16> = Vec::new();
    let mut callbacks = 0usize;
    let mut first_cb_ms: Option<f64> = None;
    let mut first_cb_samples = 0usize;
    let mut cancelled = false;
    let result = if cancel_chunks == Some(0) {
        Err(SynthError::Cancelled)
    } else if jobs > 1 && !stream_report && cancel_chunks.is_none() {
        match engine.synthesize_parallel(&text, &params) {
            Ok(v) => {
                pcm = v;
                Ok(())
            }
            Err(e) => Err(e),
        }
    } else {
        let res = engine.synthesize_with(&text, &params, None, |chunk| {
            callbacks += 1;
            if first_cb_ms.is_none() {
                first_cb_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                first_cb_samples = chunk.len();
            }
            pcm.extend_from_slice(chunk);
            if cancel_chunks.is_some_and(|n| callbacks >= n) {
                cancelled = true;
                return false;
            }
            true
        });
        if cancelled {
            Err(SynthError::Cancelled)
        } else {
            res
        }
    };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(()) => {}
        Err(SynthError::Cancelled) => {
            eprintln!(
                "cancelled after {callbacks} callbacks, {} samples",
                pcm.len()
            );
            return ExitCode::from(3);
        }
        Err(e) => {
            eprintln!("synthesis failed: {e}");
            return ExitCode::from(1);
        }
    }
    let peak = pcm.iter().map(|&x| (x as i32).abs()).max().unwrap_or(0);
    let rms = (pcm.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / pcm.len().max(1) as f64)
        .sqrt();
    if stream_report {
        eprintln!(
            "stream: init_ms={:.2} synth_ms={:.2} callbacks={} first_cb_ms={:.2} first_cb_samples={} samples={} peak={} rms={:.1} simd={}",
            init_ms, elapsed_ms, callbacks,
            first_cb_ms.unwrap_or(-1.0), first_cb_samples, pcm.len(), peak, rms, simd::backend_name()
        );
    } else {
        eprintln!(
            "zarya-tts voice={} init_ms={:.2} synth_ms={:.2} samples={} dur_ms={:.1} peak={} rms={:.1} simd={} jobs={}",
            engine.voice_name(), init_ms, elapsed_ms, pcm.len(),
            pcm.len() as f64 * 1000.0 / sr as f64, peak, rms, simd::backend_name(), jobs
        );
    }
    if let Some(out) = out {
        if let Err(e) = write_wav(&out, &pcm, sr) {
            eprintln!("write wav: {e}");
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}
