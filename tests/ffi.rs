use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use zarya_tts::ffi::*;

fn pack_dir() -> Option<String> {
    if let Ok(p) = std::env::var("ZARYA_TEST_PACK") {
        if PathBuf::from(&p).join("meta.tsv").is_file() {
            return Some(p);
        }
    }
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("voices/sonya");
    if local.join("meta.tsv").is_file() {
        return Some(local.display().to_string());
    }
    eprintln!("skipping FFI pack test: set ZARYA_TEST_PACK");
    None
}

struct CbState {
    chunks: usize,
    samples: usize,
    stop_after: usize,
}

struct CollectState {
    samples: Vec<i16>,
}

unsafe extern "C" fn collect_vec_cb(
    samples: *const i16,
    count: usize,
    _sr: u32,
    userdata: *mut c_void,
) -> c_int {
    let st = &mut *(userdata as *mut CollectState);
    let slice = std::slice::from_raw_parts(samples, count);
    st.samples.extend_from_slice(slice);
    1
}

#[repr(C)]
struct LegacyParams {
    struct_size: u32,
    voice: *const c_char,
    dict_path: *const c_char,
    rate: f32,
    pitch: f32,
    tone: f32,
    volume: f32,
    chunk_samples: u32,
    jobs: u32,
    reserved: [u32; 4],
}

fn synth_with_params(
    eng: *const zarya_tts_engine,
    text: &CString,
    params: *const zarya_tts_params,
) -> (i32, Vec<i16>) {
    let mut st = CollectState {
        samples: Vec::new(),
    };
    let rc = unsafe {
        zarya_tts_synthesize(
            eng,
            text.as_ptr(),
            params,
            Some(collect_vec_cb),
            &mut st as *mut _ as *mut c_void,
        )
    };
    (rc, st.samples)
}

unsafe extern "C" fn collect_cb(
    samples: *const i16,
    count: usize,
    sr: u32,
    userdata: *mut c_void,
) -> c_int {
    assert_eq!(sr, 22050);
    assert!(!samples.is_null());
    let st = &mut *(userdata as *mut CbState);
    st.chunks += 1;
    st.samples += count;
    if st.stop_after > 0 && st.chunks >= st.stop_after {
        0
    } else {
        1
    }
}

#[test]
fn abi_metadata_params_init() {
    assert_eq!(zarya_tts_abi_version(), 1);
    let ver = unsafe { CStr::from_ptr(zarya_tts_version()) }
        .to_str()
        .unwrap();
    assert!(!ver.is_empty());
    let mut p = zarya_tts_params::zeroed_pub();
    unsafe { zarya_tts_params_init(&mut p) };
    assert_eq!(
        p.struct_size as usize,
        std::mem::size_of::<zarya_tts_params>()
    );
    assert_eq!((p.rate, p.pitch, p.tone, p.volume), (1.0, 1.0, 0.0, 1.0));
    assert_eq!((p.chunk_samples, p.jobs), (512, 1));
    assert_eq!(p.flags, 0);
    assert!(p.preset.is_null() && p.persona.is_null());
    assert_eq!(p.pitch_semitones, 0.0);
    assert_eq!(p.formant_scale, 1.0);
    assert_eq!(
        (p.eq_low_db, p.eq_presence_db, p.eq_high_db),
        (0.0, 0.0, 0.0)
    );
    assert_eq!(p.breath_db, 0.0);
    assert_eq!(p.pause_scale, 1.0);
    unsafe { zarya_tts_params_init_low_latency(&mut p) };
    assert_eq!(p.chunk_samples, 256);
    let err = unsafe { CStr::from_ptr(zarya_tts_last_error()) };
    assert!(err.to_str().unwrap().is_empty());
    let names = unsafe { CStr::from_ptr(zarya_tts_preset_names()) }
        .to_str()
        .unwrap();
    assert_eq!(
        names,
        "neutral,warm,bright,soft,young,deep,radio,resonant,whisper,velvet,warmbreath,softlow"
    );
}

#[test]
fn size_aware_init_does_not_overwrite_legacy_buffer() {
    #[repr(C)]
    struct LegacyWithCanary {
        params: std::mem::MaybeUninit<LegacyParams>,
        canary: u64,
    }
    let mut data = LegacyWithCanary {
        params: std::mem::MaybeUninit::uninit(),
        canary: 0x1122334455667788,
    };
    unsafe {
        assert_eq!(
            zarya_tts_params_init_sized(
                data.params.as_mut_ptr().cast(),
                std::mem::size_of::<LegacyParams>(),
                1
            ),
            ZARYA_TTS_OK
        );
        let params = data.params.assume_init();
        assert_eq!(
            params.struct_size as usize,
            std::mem::size_of::<LegacyParams>()
        );
        assert_eq!(params.chunk_samples, 256);
        assert_eq!(params.volume, 1.0);
    }
    assert_eq!(data.canary, 0x1122334455667788);
}

trait ParamsInit {
    fn zeroed_pub() -> Self;
}
impl ParamsInit for zarya_tts_params {
    fn zeroed_pub() -> Self {
        Self {
            struct_size: 0,
            voice: std::ptr::null(),
            dict_path: std::ptr::null(),
            rate: 0.0,
            pitch: 0.0,
            tone: 0.0,
            volume: 0.0,
            chunk_samples: 0,
            jobs: 0,
            reserved: [0; 4],
            flags: 0,
            preset: std::ptr::null(),
            persona: std::ptr::null(),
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

#[test]
fn error_paths_and_null_safety() {
    unsafe {
        zarya_tts_engine_free(std::ptr::null_mut());
        zarya_tts_stream_free(std::ptr::null_mut());
        zarya_tts_string_free(std::ptr::null_mut());
        zarya_tts_stream_cancel(std::ptr::null_mut());
        let mut eng = std::ptr::null_mut();
        assert_eq!(
            zarya_tts_engine_new(std::ptr::null(), std::ptr::null_mut()),
            ZARYA_TTS_ERR_INVALID
        );
        let bad = CString::new("/definitely/missing/zarya-pack").unwrap();
        assert_eq!(
            zarya_tts_engine_new(bad.as_ptr(), &mut eng),
            ZARYA_TTS_ERR_IO
        );
        assert!(eng.is_null());
        assert!(!zarya_tts_last_error().is_null());
        let mut js = std::ptr::null_mut();
        assert_eq!(
            zarya_tts_list_voices(std::ptr::null(), std::ptr::null_mut()),
            ZARYA_TTS_ERR_INVALID
        );
        let empty = CString::new("/definitely/missing").unwrap();
        assert_eq!(zarya_tts_list_voices(empty.as_ptr(), &mut js), ZARYA_TTS_OK);
        assert!(!js.is_null());
        let s = CStr::from_ptr(js).to_str().unwrap();
        assert_eq!(s, "[]");
        zarya_tts_string_free(js);
    }
}

#[test]
fn engine_stream_synthesize_and_list_voices() {
    let Some(pack) = pack_dir() else {
        return;
    };
    let cpack = CString::new(pack.clone()).unwrap();
    unsafe {
        let mut eng = std::ptr::null_mut();
        assert_eq!(zarya_tts_engine_new(cpack.as_ptr(), &mut eng), ZARYA_TTS_OK);
        assert!(!eng.is_null());
        let name = CStr::from_ptr(zarya_tts_engine_voice_name(eng))
            .to_str()
            .unwrap();
        assert_eq!(name, "sonya");
        assert_eq!(zarya_tts_engine_sample_rate(eng), 22050);
        let mut p = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init_low_latency(&mut p);
        let mut stream = std::ptr::null_mut();
        assert_eq!(zarya_tts_stream_new(eng, &p, &mut stream), ZARYA_TTS_OK);
        assert!(!stream.is_null());
        let text = CString::new("Привет, как дела?").unwrap();
        let mut st = CbState {
            chunks: 0,
            samples: 0,
            stop_after: 0,
        };
        let rc = zarya_tts_stream_synthesize(
            stream,
            text.as_ptr(),
            Some(collect_cb),
            &mut st as *mut _ as *mut c_void,
        );
        assert_eq!(rc, ZARYA_TTS_OK);
        assert!(st.chunks > 2, "chunks {}", st.chunks);
        assert!(st.samples > 20000, "samples {}", st.samples);

        // Busy rejection while synthesizing is covered by returning zero from
        // the callback and checking cancellation.
        let mut st2 = CbState {
            chunks: 0,
            samples: 0,
            stop_after: 1,
        };
        let rc = zarya_tts_stream_synthesize(
            stream,
            text.as_ptr(),
            Some(collect_cb),
            &mut st2 as *mut _ as *mut c_void,
        );
        assert_eq!(rc, ZARYA_TTS_ERR_CANCELLED);
        assert_eq!(st2.chunks, 1);

        // Reuse the stream after cancellation.
        st.stop_after = 0;
        st.chunks = 0;
        st.samples = 0;
        let rc = zarya_tts_stream_synthesize(
            stream,
            text.as_ptr(),
            Some(collect_cb),
            &mut st as *mut _ as *mut c_void,
        );
        assert_eq!(rc, ZARYA_TTS_OK);
        assert!(st.chunks > 2);

        // Null callback/text errors.
        assert_eq!(
            zarya_tts_stream_synthesize(stream, text.as_ptr(), None, std::ptr::null_mut()),
            ZARYA_TTS_ERR_INVALID
        );
        zarya_tts_stream_free(stream);
        // Engine outlives stream; freeing engine now is also safe.
        zarya_tts_engine_free(eng);

        let root = CString::new(pack).unwrap();
        let mut js: *mut c_char = std::ptr::null_mut();
        assert_eq!(zarya_tts_list_voices(root.as_ptr(), &mut js), ZARYA_TTS_OK);
        let json = CStr::from_ptr(js).to_str().unwrap().to_string();
        zarya_tts_string_free(js);
        assert!(json.contains("\"name\":\"sonya\""), "{json}");
        assert!(json.contains("\"sample_rate\":22050"), "{json}");
    }
}

#[test]
fn one_shot_and_concurrent_cancel() {
    let Some(pack) = pack_dir() else {
        return;
    };
    let cpack = CString::new(pack).unwrap();
    unsafe {
        let mut eng = std::ptr::null_mut();
        assert_eq!(zarya_tts_engine_new(cpack.as_ptr(), &mut eng), ZARYA_TTS_OK);
        let mut p = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut p);
        p.chunk_samples = 128;
        let text = CString::new("Сегодня хорошая погода, и мы пойдём гулять в парк после работы.")
            .unwrap();
        let mut st = CbState {
            chunks: 0,
            samples: 0,
            stop_after: 0,
        };
        let rc = zarya_tts_synthesize(
            eng,
            text.as_ptr(),
            &p,
            Some(collect_cb),
            &mut st as *mut _ as *mut c_void,
        );
        assert_eq!(rc, ZARYA_TTS_OK);
        assert!(st.samples > 50000);

        let mut stream = std::ptr::null_mut();
        assert_eq!(zarya_tts_stream_new(eng, &p, &mut stream), ZARYA_TTS_OK);
        let seen = AtomicUsize::new(0);
        let sp = stream as usize;
        let seen_ptr = &seen as *const AtomicUsize as usize;
        unsafe extern "C" fn cb_cancel(
            _samples: *const i16,
            _count: usize,
            _sr: u32,
            userdata: *mut c_void,
        ) -> c_int {
            let pair = userdata as *const (usize, usize);
            let (stream_addr, seen_addr) = *pair;
            let seen = &*(seen_addr as *const AtomicUsize);
            if seen.fetch_add(1, Ordering::Relaxed) == 0 {
                zarya_tts_stream_cancel(stream_addr as *mut zarya_tts_stream);
            }
            1
        }
        let pair = (sp, seen_ptr);
        let rc = zarya_tts_stream_synthesize(
            stream,
            text.as_ptr(),
            Some(cb_cancel),
            &pair as *const _ as *mut c_void,
        );
        assert_eq!(rc, ZARYA_TTS_ERR_CANCELLED);
        assert!(seen.load(Ordering::Relaxed) <= 3);
        zarya_tts_stream_free(stream);
        zarya_tts_engine_free(eng);
    }
}

#[test]
fn presets_persona_overrides_and_legacy_params() {
    let Some(pack) = pack_dir() else {
        return;
    };
    let cpack = CString::new(pack).unwrap();
    let text = CString::new("Привет, как дела?").unwrap();
    unsafe {
        let mut eng = std::ptr::null_mut();
        assert_eq!(zarya_tts_engine_new(cpack.as_ptr(), &mut eng), ZARYA_TTS_OK);

        let mut neutral = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut neutral);
        let (rc, base) = synth_with_params(eng, &text, &neutral);
        assert_eq!(rc, ZARYA_TTS_OK);
        assert!(base.len() > 20000);

        let warm_name = CString::new("warm").unwrap();
        let mut warm = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut warm);
        warm.preset = warm_name.as_ptr();
        let (rc, warm_pcm) = synth_with_params(eng, &text, &warm);
        assert_eq!(rc, ZARYA_TTS_OK);
        assert_ne!(warm_pcm, base);
        // Deterministic repeat.
        let (_, warm_again) = synth_with_params(eng, &text, &warm);
        assert_eq!(warm_pcm, warm_again);

        // Alias and persona precedence.
        let smooth = CString::new("smooth").unwrap();
        let velvet = CString::new("velvet").unwrap();
        let mut alias = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut alias);
        alias.preset = smooth.as_ptr();
        let (_, alias_pcm) = synth_with_params(eng, &text, &alias);
        alias.preset = velvet.as_ptr();
        let (_, velvet_pcm) = synth_with_params(eng, &text, &alias);
        assert_eq!(alias_pcm, velvet_pcm);

        let mut persona_only = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut persona_only);
        persona_only.persona = warm_name.as_ptr();
        let (_, persona_pcm) = synth_with_params(eng, &text, &persona_only);
        assert_eq!(persona_pcm, warm_pcm);
        // preset wins over persona when both are set.
        let neutral_name = CString::new("neutral").unwrap();
        persona_only.preset = neutral_name.as_ptr();
        let (_, preset_wins) = synth_with_params(eng, &text, &persona_only);
        assert_eq!(preset_wins, base);

        // Explicit style override vs inherit: formant 1.0 inherits the preset
        // value unless the flag forces neutral.
        let mut inherit = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut inherit);
        inherit.preset = warm_name.as_ptr();
        inherit.formant_scale = 1.0;
        let (_, inherit_pcm) = synth_with_params(eng, &text, &inherit);
        assert_eq!(inherit_pcm, warm_pcm);
        inherit.flags = ZARYA_TTS_PARAM_FORMANT_SET;
        let (_, forced_pcm) = synth_with_params(eng, &text, &inherit);
        assert_eq!(forced_pcm.len(), warm_pcm.len());
        assert_ne!(forced_pcm, warm_pcm);

        // Invalid preset fails stream_new listing available presets.
        let bad = CString::new("nope").unwrap();
        let mut badp = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut badp);
        badp.preset = bad.as_ptr();
        let mut stream = std::ptr::null_mut();
        assert_eq!(
            zarya_tts_stream_new(eng, &badp, &mut stream),
            ZARYA_TTS_ERR_INVALID
        );
        assert!(stream.is_null());
        let err = CStr::from_ptr(zarya_tts_last_error()).to_str().unwrap();
        assert!(err.contains("unknown preset 'nope'"), "{err}");
        assert!(err.contains("neutral, warm, bright"), "{err}");

        // Legacy 0.1 struct layout is accepted and renders neutral.
        let legacy = LegacyParams {
            struct_size: std::mem::size_of::<LegacyParams>() as u32,
            voice: std::ptr::null(),
            dict_path: std::ptr::null(),
            rate: 1.0,
            pitch: 1.0,
            tone: 0.0,
            volume: 1.0,
            chunk_samples: 512,
            jobs: 1,
            reserved: [0; 4],
        };
        assert_eq!(
            std::mem::size_of::<LegacyParams>(),
            if cfg!(target_pointer_width = "64") {
                64
            } else {
                52
            }
        );
        let (rc, legacy_pcm) = synth_with_params(
            eng,
            &text,
            &legacy as *const LegacyParams as *const zarya_tts_params,
        );
        assert_eq!(rc, ZARYA_TTS_OK);
        assert_eq!(legacy_pcm, base);
        // Partial sizes between legacy and current are rejected.
        let mut partial = zarya_tts_params::zeroed_pub();
        zarya_tts_params_init(&mut partial);
        partial.struct_size = std::mem::size_of::<LegacyParams>() as u32 + 4;
        let mut bad_stream = std::ptr::null_mut();
        assert_eq!(
            zarya_tts_stream_new(eng, &partial, &mut bad_stream),
            ZARYA_TTS_ERR_INVALID
        );
        zarya_tts_engine_free(eng);
    }
}
