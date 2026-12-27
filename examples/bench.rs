//! Microbenchmark for the Zarya engine: init, streaming latency, cancel,
//! parallel speedup and SIMD overlap-add throughput.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zarya_tts::simd;
use zarya_tts::{SynthEngine, SynthError, SynthParams};

fn pack_dir() -> PathBuf {
    if let Ok(p) = std::env::var("ZARYA_TEST_PACK") {
        return PathBuf::from(p);
    }
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("voices/sonya");
    if local.join("meta.tsv").is_file() {
        return local;
    }
    PathBuf::from("voices/sonya")
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    let dir = pack_dir();
    let mut init_ms = Vec::new();
    let mut engine = None;
    for _ in 0..7 {
        let t = Instant::now();
        let e = SynthEngine::open(&dir).expect("open pack; set ZARYA_TEST_PACK");
        init_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        engine = Some(e);
    }
    let eng = engine.unwrap();
    println!(
        "engine voice={} sr={} version={} simd={} init_median_ms={:.2} init_min_ms={:.2}",
        eng.voice_name(),
        eng.sample_rate(),
        eng.version(),
        simd::backend_name(),
        median(init_ms.clone()),
        init_ms.iter().cloned().fold(f64::INFINITY, f64::min)
    );

    let short = "Привет, как дела?";
    let long = "Сегодня хорошая погода, и мы пойдём гулять в парк после работы. Пожалуйста, повторите ещё раз. Москва — столица России.";
    let p = SynthParams::default();
    for (name, text) in [("short", short), ("long", long)] {
        let mut times = Vec::new();
        let mut pcm_len = 0usize;
        for _ in 0..5 {
            let t = Instant::now();
            let pcm = eng.synthesize_vec(text, &p).unwrap();
            pcm_len = pcm.len();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let ms = median(times);
        let audio_ms = pcm_len as f64 * 1000.0 / eng.sample_rate() as f64;
        println!(
            "synth {name}: median_ms={ms:.2} audio_ms={audio_ms:.1} rtf={:.3} samples={pcm_len}",
            ms / audio_ms
        );
    }

    // Persona/preset DSP throughput and first-callback latency.
    for preset in ["warm", "whisper", "softlow"] {
        let pp = SynthParams {
            preset: preset.to_string(),
            ..SynthParams::default()
        };
        let mut times = Vec::new();
        let mut pcm_len = 0usize;
        for _ in 0..5 {
            let t = Instant::now();
            let pcm = eng.synthesize_vec(long, &pp).unwrap();
            pcm_len = pcm.len();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let ms = median(times);
        let audio_ms = pcm_len as f64 * 1000.0 / eng.sample_rate() as f64;
        let mut stream_params = SynthParams::low_latency();
        stream_params.preset = preset.to_string();
        let mut firsts = Vec::new();
        for _ in 0..7 {
            let t0 = Instant::now();
            let mut first = None;
            eng.synthesize_with(long, &stream_params, None, |_c| {
                if first.is_none() {
                    first = Some(t0.elapsed().as_secs_f64() * 1000.0);
                }
                true
            })
            .unwrap();
            firsts.push(first.unwrap_or(-1.0));
        }
        println!(
            "preset {preset}: median_ms={ms:.2} rtf={:.3} samples={pcm_len} stream_first_cb_median_ms={:.2}",
            ms / audio_ms,
            median(firsts)
        );
    }

    // Streaming first callback and cancel latency with the low-latency params.
    let low = SynthParams::low_latency();
    let mut first_ms = Vec::new();
    for _ in 0..7 {
        let t0 = Instant::now();
        let mut first = None;
        eng.synthesize_with(long, &low, None, |_c| {
            if first.is_none() {
                first = Some(t0.elapsed().as_secs_f64() * 1000.0);
            }
            true
        })
        .unwrap();
        first_ms.push(first.unwrap_or(-1.0));
    }
    let mut spans = Vec::new();
    let mut chunks = 0usize;
    eng.synthesize_with(long, &low, None, |c| {
        chunks += 1;
        spans.push(c.len());
        true
    })
    .unwrap();
    let cancel_ms = {
        let t0 = Instant::now();
        let mut n = 0usize;
        let err = eng
            .synthesize_with(long, &low, None, |_| {
                n += 1;
                n <= 2
            })
            .unwrap_err();
        assert!(matches!(err, SynthError::Cancelled));
        t0.elapsed().as_secs_f64() * 1000.0
    };
    let flag = AtomicBool::new(false);
    let concurrent_cancel_us = {
        let t0 = Instant::now();
        let err = eng
            .synthesize_with(long, &low, Some(&flag), |_| {
                flag.store(true, Ordering::Relaxed);
                true
            })
            .unwrap_err();
        assert!(matches!(err, SynthError::Cancelled));
        t0.elapsed().as_secs_f64() * 1e6
    };
    println!(
        "stream: first_cb_median_ms={:.2} max_ms={:.2} callbacks={} chunk_max={} cancel_after2_ms={:.2} concurrent_cancel_us={:.1}",
        median(first_ms.clone()),
        first_ms.iter().cloned().fold(0.0f64, f64::max),
        chunks,
        spans.iter().copied().max().unwrap_or(0),
        cancel_ms,
        concurrent_cancel_us
    );

    // Parallel synthesis on a multi-sentence text.
    let multi = long.repeat(4);
    let mut base_ms = None;
    for jobs in [1usize, 2, 4] {
        let q = SynthParams {
            jobs,
            ..SynthParams::default()
        };
        let mut ts = Vec::new();
        let mut len = 0;
        for _ in 0..5 {
            let t = Instant::now();
            let pcm = eng.synthesize_parallel(&multi, &q).unwrap();
            len = pcm.len();
            ts.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let ms = median(ts);
        if jobs == 1 {
            base_ms = Some(ms);
        }
        println!(
            "parallel jobs={jobs}: median_ms={ms:.2} speedup={:.2} samples={len}",
            base_ms.unwrap() / ms
        );
    }

    // SIMD kernel throughput: overlap-add + weight accumulation.
    let n = 4096usize;
    let src: Vec<i16> = (0..n).map(|i| ((i * 17) % 30000) as i16).collect();
    let w: Vec<f32> = (0..n).map(|i| (i as f32 / n as f32).sin().abs()).collect();
    let mut dst = vec![0f32; n];
    let mut wsum = vec![0f32; n];
    let iters = 20000usize;
    let t = Instant::now();
    for _ in 0..iters {
        simd::mix_add_f32_and_wsum(&mut dst, &mut wsum, &src, &w);
    }
    let dt = t.elapsed();
    let samples = (iters * n) as f64;
    println!(
        "simd overlap-add ({}): {:.1} Msample-add/s ({:.1} ns/sample)",
        simd::backend_name(),
        samples / dt.as_secs_f64() / 1e6,
        dt.as_nanos() as f64 / samples
    );
    let _ = dst[0] + wsum[0];
    let _ = Duration::ZERO;
}
