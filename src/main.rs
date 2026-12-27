//! zarya-tts — command-line frontend for the Zarya synthesis engine.
use std::env;
use std::fs::File;
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use zarya_tts::g2p;
use zarya_tts::simd;
use zarya_tts::style;
use zarya_tts::synth::{SynthEngine, SynthError, SynthParams};

fn write_wav(path: &str, samples: &[i16], sr: u32) -> Result<(), String> {
    let data_len = (samples.len() * 2) as u32;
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

fn cli_dictionary(dict_path: Option<&str>) -> g2p::Dictionary {
    let mut dict = g2p::builtin_dictionary();
    if let Some(dp) = dict_path {
        if !dp.is_empty() {
            let p = std::path::Path::new(dp);
            if p.exists() {
                if let Err(e) = dict.load_file(p) {
                    eprintln!("dictionary error: {e}");
                } else {
                    dict.rebuild_stress_model();
                }
            }
        }
    }
    dict
}

fn print_phones(text: &str, dict_path: Option<&str>) {
    let dict = cli_dictionary(dict_path);
    let segs = g2p::text_to_segments(text, &dict);
    for (si, seg) in segs.iter().enumerate() {
        let mut out = String::new();
        let mut cur: Vec<char> = Vec::new();
        let mut first = true;
        let flush = |cur: &mut Vec<char>, out: &mut String, first: &mut bool| {
            if cur.is_empty() {
                return;
            }
            g2p::apply_voicing_chars(cur);
            if !*first {
                out.push('|');
            }
            *first = false;
            out.push('#');
            for &c in cur.iter() {
                out.push(c);
            }
            out.push('#');
            cur.clear();
        };
        for item in &seg.items {
            match item {
                g2p::TargetItem::Phone(tp) => {
                    if tp.sym != "#" && !tp.sym.is_empty() {
                        if let Some(c) = tp.sym.chars().next() {
                            cur.push(c);
                        }
                    }
                }
                g2p::TargetItem::PauseMs(_) => flush(&mut cur, &mut out, &mut first),
            }
        }
        flush(&mut cur, &mut out, &mut first);
        println!(
            "{si}: {out}{}",
            if seg.question {
                " ?"
            } else if seg.exclaim {
                " !"
            } else {
                ""
            }
        );
    }
}

fn dump_plan_cli(text: &str, dict_path: Option<&str>) {
    let dict = cli_dictionary(dict_path);
    let segs = g2p::text_to_segments(text, &dict);
    for (si, seg) in segs.iter().enumerate() {
        let mut chars: Vec<char> = Vec::new();
        let mut ends: Vec<u8> = Vec::new();
        let flush = |chars: &mut Vec<char>, ends: &mut Vec<u8>, pause: Option<u32>| {
            if chars.is_empty() {
                return;
            }
            g2p::apply_voicing_chars(chars);
            let raw: String = chars.iter().collect();
            let bits: String = ends
                .iter()
                .map(|&b| if b != 0 { '1' } else { '0' })
                .collect();
            println!(
                "P\t{}\t{}\t{}\t{}\t{}",
                if seg.question { 1 } else { 0 },
                if seg.exclaim { 1 } else { 0 },
                pause.map(|p| p as i64).unwrap_or(-1),
                raw,
                bits
            );
            chars.clear();
            ends.clear();
        };
        for item in &seg.items {
            match item {
                g2p::TargetItem::Phone(tp) => {
                    if tp.sym != "#" && !tp.sym.is_empty() {
                        if let Some(c) = tp.sym.chars().next() {
                            chars.push(c);
                            ends.push(if tp.words_after { 1 } else { 0 });
                        }
                    }
                }
                g2p::TargetItem::PauseMs(ms) => flush(&mut chars, &mut ends, Some(*ms)),
            }
        }
        flush(&mut chars, &mut ends, None);
        let _ = si;
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let mut text = String::new();
    let mut text_file: Option<String> = None;
    let mut out: Option<String> = None;
    let mut pack: Option<String> = None;
    let mut params = SynthParams::default();
    let mut print_phon = false;
    let mut dump_plan = false;
    let mut list_presets = false;
    let mut stream_report = false;
    let mut cancel_chunks: Option<usize> = None;
    let mut jobs = 1usize;
    let mut i = 1usize;
    while i < args.len() {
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
                println!("usage: zarya-tts --text TEXT|--text-file FILE [--out WAV] [--pack DIR] [--voice sonya] [--dict PATH] [--preset NAME|--persona NAME] [--list-presets] [--pitch-semitones ST] [--formant F] [--eq-low DB] [--eq-presence DB] [--eq-high DB] [--breath-db DB] [--pause-scale F] [--rate R] [--pitch P] [--tone T] [--volume V] [--chunk N] [--jobs N] [--stream] [--cancel-chunks N] [--print-phones] [--dump-plan] [--simd] [--version]");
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
    if print_phon {
        print_phones(&text, params.dict_path.as_deref());
        return ExitCode::SUCCESS;
    }
    if dump_plan {
        dump_plan_cli(&text, params.dict_path.as_deref());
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
    let result = if jobs > 1 && !stream_report {
        match engine.synthesize_parallel(&text, &params) {
            Ok(v) => {
                pcm = v;
                Ok(())
            }
            Err(e) => Err(e),
        }
    } else {
        let cancel_flag = AtomicBool::new(false);
        let _ = &cancel_flag;
        let res = engine.synthesize_with(&text, &params, None, |chunk| {
            callbacks += 1;
            if first_cb_ms.is_none() {
                first_cb_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                first_cb_samples = chunk.len();
            }
            if let Some(n) = cancel_chunks {
                if callbacks > n {
                    cancelled = true;
                    return false;
                }
            }
            pcm.extend_from_slice(chunk);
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
