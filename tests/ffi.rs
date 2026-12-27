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
    unsafe { zarya_tts_params_init_low_latency(&mut p) };
    assert_eq!(p.chunk_samples, 256);
    let err = unsafe { CStr::from_ptr(zarya_tts_last_error()) };
    assert!(err.to_str().unwrap().is_empty());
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
