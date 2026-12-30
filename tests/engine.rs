use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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
    eprintln!("skipping engine test: set ZARYA_TEST_PACK to a voice pack directory");
    None
}

fn engine() -> Option<SynthEngine> {
    let dir = pack_dir()?;
    Some(SynthEngine::open(&dir).expect("open pack"))
}

#[test]
fn sonya_limits_active_speech_independently_of_padding_and_pitch() {
    let Some(eng) = engine() else { return };
    if eng.voice_name() != "sonya" {
        return;
    }
    for pitch in [0.5, 1.0, 2.0] {
        let params = SynthParams {
            pitch,
            ..Default::default()
        };
        for text in ["и", "E", "Словарь", "Выполнение", "Кнопка", "На ощупь"]
        {
            let pcm = eng.synthesize_vec(text, &params).unwrap();
            let peak = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap();
            assert!(
                (4000..=21000).contains(&peak),
                "{text} at {pitch}: peak {peak}"
            );
            let mut sum = 0.0;
            let mut count = 0;
            for frame in pcm.chunks(441) {
                let energy = frame.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>();
                if energy > (frame.len() as f64) * 400.0_f64.powi(2) {
                    sum += energy;
                    count += frame.len();
                }
            }
            let rms = (sum / count as f64).sqrt();
            assert!(
                (900.0..8000.0).contains(&rms),
                "{text} at {pitch}: active RMS {rms}"
            );
        }
    }
}

#[test]
fn pack_metadata_and_smoke() {
    let Some(eng) = engine() else {
        return;
    };
    assert_eq!(eng.voice_name(), "sonya");
    assert_eq!(eng.sample_rate(), 22050);
    assert!(!eng.version().is_empty());
    let p = SynthParams::default();
    let pcm = eng.synthesize_vec("Привет", &p).unwrap();
    assert!(pcm.len() > 12000 && pcm.len() < 18000, "len {}", pcm.len());
    let peak = pcm.iter().map(|&x| (x as i32).abs()).max().unwrap();
    assert!(peak > 4000 && peak < 32767, "peak {peak}");
    assert_eq!(eng.synthesize_vec("   ...", &p).unwrap().len(), 0);
}

#[test]
fn open_samples_file_and_validate_offset() {
    let Some(dir) = pack_dir() else {
        return;
    };
    let file = std::fs::File::open(dir.join("samples.pcm")).unwrap();
    let engine = SynthEngine::open_with_samples(&dir, file.try_clone().unwrap(), 0).unwrap();
    let standard = SynthEngine::open(&dir).unwrap();
    let params = SynthParams::default();
    assert_eq!(
        engine.synthesize_vec("Проверка", &params).unwrap(),
        standard.synthesize_vec("Проверка", &params).unwrap()
    );
    assert!(matches!(
        SynthEngine::open_with_samples(&dir, file, u64::MAX),
        Err(SynthError::Invalid(_))
    ));
}

#[test]
fn latin_and_mixed_sentences_produce_audio() {
    let Some(eng) = engine() else { return };
    for text in [
        "Hello, how are you today?",
        "Откройте Settings и выберите Sound.",
        "Press Ctrl+S.",
    ] {
        let pcm = eng.synthesize_vec(text, &SynthParams::default()).unwrap();
        assert!(pcm.len() > 10_000, "{text}: {}", pcm.len());
        assert!(pcm.iter().any(|&v| v.unsigned_abs() > 1000), "{text}");
    }
}

#[test]
fn character_navigation_and_long_continuous_stream() {
    let Some(eng) = engine() else { return };
    let params = SynthParams::low_latency();
    for symbol in ["ъ", "й", "Z", "0", "?", "@", "₽", " ", "\t", "🙂", "π"] {
        let pcm = eng.synthesize_vec(symbol, &params).unwrap();
        assert!(
            pcm.len() > 2000 && pcm.iter().any(|&v| v.unsigned_abs() > 100),
            "{symbol:?}"
        );
    }
    let text = "Проверка длинной строки без знаков препинания ".repeat(100);
    let t0 = Instant::now();
    let mut calls = 0;
    let result = eng.synthesize_with(&text, &params, None, |_| {
        calls += 1;
        false
    });
    assert!(matches!(result, Err(SynthError::Cancelled)));
    assert_eq!(calls, 1);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "first callback took {:?}",
        t0.elapsed()
    );
    let pre_cancel = AtomicBool::new(true);
    assert!(matches!(
        eng.synthesize_with("", &params, Some(&pre_cancel), |_| true),
        Err(SynthError::Cancelled)
    ));
}

#[test]
fn navigation_alphabet_and_symbols_have_audible_bounded_pcm() {
    let Some(eng) = engine() else { return };
    let symbols = (' '..='~')
        .chain('А'..='я')
        .chain("ёЁ₽€£№§…—±÷×√≤≥≠∞°©®™‰απ✓•❤🙂\t\n\r\0".chars());
    for (rate, pitch) in [(1.0, 1.0), (1.48, 0.5), (1.0, 2.0)] {
        let params = SynthParams {
            rate,
            pitch,
            ..SynthParams::low_latency()
        };
        for ch in symbols.clone() {
            let pcm = eng.synthesize_vec(&ch.to_string(), &params).unwrap();
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            let active = pcm.iter().filter(|s| s.unsigned_abs() > 200).count();
            assert!(
                (500..=24000).contains(&peak) && active > 80,
                "{ch:?} rate={rate} pitch={pitch} peak={peak} active={active}"
            );
        }
    }
}

#[test]
fn isolated_names_preserve_volume_and_tempo_controls() {
    let Some(eng) = engine() else { return };
    for symbol in [
        "а",
        "п",
        "р",
        "л",
        "ч",
        "Q",
        "5",
        "ы",
        "A",
        "B",
        "P",
        "T",
        "9",
        "?",
        "£",
        "❤\u{fe0f}",
        "PDF",
        "Словарь",
        "Ссылка",
        "Сообщение",
        "Settings",
    ] {
        let mut params = SynthParams::default();
        let normal = eng.synthesize_vec(symbol, &params).unwrap();
        assert!(normal.iter().all(|v| v.unsigned_abs() <= 24000));
        params.volume = 0.5;
        let half = eng.synthesize_vec(symbol, &params).unwrap();
        assert_eq!(normal.len(), half.len());
        assert!(normal
            .iter()
            .zip(half)
            .all(|(&a, b)| (i32::from(a) - 2 * i32::from(b)).abs() <= 1));
        params.volume = 0.0;
        let muted = eng.synthesize_vec(symbol, &params).unwrap();
        assert_eq!(muted.len(), normal.len());
        assert!(muted.iter().all(|&v| v == 0));
        params.volume = 1.0;
        params.rate = 1.5;
        let fast = eng.synthesize_vec(symbol, &params).unwrap();
        assert!(fast.len() < normal.len(), "{symbol:?}");
        assert_eq!(fast.first(), Some(&0));
        assert_eq!(fast.last(), Some(&0));
    }
}

#[test]
fn streaming_matches_vec_and_chunks() {
    let Some(eng) = engine() else {
        return;
    };
    let text = "Сегодня хорошая погода, и мы пойдём гулять в парк после работы.";
    let mut p = SynthParams::default();
    p.chunk_samples = 128;
    let full = eng.synthesize_vec(text, &p).unwrap();
    let mut parts: Vec<i16> = Vec::new();
    let mut sizes = Vec::new();
    let t0 = Instant::now();
    let mut first_ms = None;
    eng.synthesize_with(text, &p, None, |c| {
        if first_ms.is_none() {
            first_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
        }
        sizes.push(c.len());
        parts.extend_from_slice(c);
        true
    })
    .unwrap();
    assert_eq!(full, parts);
    assert!(sizes.len() > 20, "callbacks {}", sizes.len());
    assert!(sizes.iter().take(sizes.len() - 1).all(|&n| n == 128));
    assert!(sizes.last().copied().unwrap_or(0) <= 128);
    let first = first_ms.unwrap();
    assert!(first < 50.0, "first callback {first:.2} ms");
}

#[test]
fn streaming_splits_are_independent_of_callback_size() {
    let Some(eng) = engine() else { return };
    let text = "Около моря медленно плыли облака и волны набегали на берег ".repeat(5);
    for rate in [1.0, 1.48] {
        let render = |chunk_samples| {
            let params = SynthParams {
                rate,
                chunk_samples,
                ..Default::default()
            };
            eng.synthesize_vec(&text, &params).unwrap()
        };
        let reference = render(65536);
        for block in [64, 257, 1024] {
            let chunks = render(block);
            assert_eq!(chunks.len(), reference.len());
            assert!(chunks == reference, "rate {rate} block {block}");
        }
    }
}

#[test]
fn callback_and_concurrent_cancel() {
    let Some(eng) = engine() else {
        return;
    };
    let text = "Пожалуйста, повторите ещё раз. Сегодня хорошая погода, и мы пойдём гулять в парк после работы.";
    let mut p = SynthParams::default();
    p.chunk_samples = 256;

    let mut calls = 0usize;
    let err = eng
        .synthesize_with(text, &p, None, |_| {
            calls += 1;
            false
        })
        .unwrap_err();
    assert!(matches!(err, SynthError::Cancelled));
    assert_eq!(calls, 1);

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
}

#[test]
fn parallel_matches_sequential() {
    let Some(eng) = engine() else {
        return;
    };
    let text = "Привет. Как дела? Файл PDF. Ты сегодня придёшь домой? Где находится метро?";
    let p = SynthParams {
        jobs: 1,
        ..SynthParams::default()
    };
    let seq = eng.synthesize_vec(text, &p).unwrap();
    let par = eng
        .synthesize_parallel(
            text,
            &SynthParams {
                jobs: 4,
                ..p.clone()
            },
        )
        .unwrap();
    assert_eq!(
        seq.len(),
        par.len(),
        "sequential {} vs parallel {}",
        seq.len(),
        par.len()
    );
    if let Some(i) = seq.iter().zip(par.iter()).position(|(a, b)| a != b) {
        panic!(
            "first parallel mismatch at sample {i}: {} vs {}",
            seq[i], par[i]
        );
    }
}

#[test]
fn params_rate_pitch_volume_and_dictionary() {
    let Some(eng) = engine() else {
        return;
    };
    let base = SynthParams::default();
    let a = eng.synthesize_vec("Привет", &base).unwrap();

    let fast = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                rate: 1.5,
                ..base.clone()
            },
        )
        .unwrap();
    let slow = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                rate: 0.7,
                ..base.clone()
            },
        )
        .unwrap();
    assert!(fast.len() < a.len() && slow.len() > a.len());

    let half = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                volume: 0.5,
                ..base.clone()
            },
        )
        .unwrap();
    let loud = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                volume: 2.0,
                ..base.clone()
            },
        )
        .unwrap();
    let rms =
        |v: &[i16]| (v.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
    // At low levels the control is linear. Above the peak limit the
    // loudness still increases, with a smaller gain on the loudest cycles.
    let ratio = rms(&a) / rms(&half).max(1.0);
    assert!(ratio > 1.7 && ratio < 2.2, "volume ratio {ratio}");
    assert!(rms(&loud) > rms(&a));
    assert!(loud.iter().all(|s| s.unsigned_abs() <= 24000));
    let quiet = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                volume: 0.0,
                ..base.clone()
            },
        )
        .unwrap();
    assert!(quiet.iter().all(|&x| x == 0));

    let boosted = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                pitch: 1.4,
                ..base.clone()
            },
        )
        .unwrap();
    assert_ne!(boosted, a);
    let toned = eng
        .synthesize_vec(
            "Привет",
            &SynthParams {
                tone: 0.7,
                ..base.clone()
            },
        )
        .unwrap();
    assert_ne!(toned, a);

    let dir = std::env::temp_dir().join(format!("zarya-eng-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dp = dir.join("ru_stress.tsv");
    std::fs::write(&dp, "мама\t2\n").unwrap();
    let d1 = eng
        .synthesize_vec(
            "мама",
            &SynthParams {
                dict_path: Some(dp.display().to_string()),
                ..base.clone()
            },
        )
        .unwrap();
    let d0 = eng.synthesize_vec("мама", &base).unwrap();
    assert_ne!(d0, d1);
    let bad = dir.join("bad.tsv");
    std::fs::write(&bad, "[stress]\nслово\tне число\n").unwrap();
    let err = eng.synthesize_vec(
        "слово",
        &SynthParams {
            dict_path: Some(bad.display().to_string()),
            ..base.clone()
        },
    );
    assert!(err.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
