//! Stable C ABI v1 for the Zarya engine.
//!
//! All handles are opaque to C callers. Strings returned through out-pointers
//! are allocated by the library and must be released with
//! [`zarya_tts_string_free`]; strings returned directly as `const char *` stay
//! valid until the owning handle is freed. Audio callbacks receive a borrowed
//! slice valid only for the duration of the callback. Call cancellation is
//! thread-safe through [`zarya_tts_stream_cancel`].
#![allow(non_camel_case_types)]

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::style;
use crate::synth::{SynthEngine, SynthError, SynthParams, SAMPLE_RATE};

pub const ZARYA_TTS_ABI_VERSION: c_uint = 1;

pub const ZARYA_TTS_OK: c_int = 0;
pub const ZARYA_TTS_ERR_INVALID: c_int = -1;
pub const ZARYA_TTS_ERR_IO: c_int = -2;
pub const ZARYA_TTS_ERR_SYNTH: c_int = -3;
pub const ZARYA_TTS_ERR_CANCELLED: c_int = -4;
pub const ZARYA_TTS_ERR_BUSY: c_int = -5;
pub const ZARYA_TTS_ERR_PANIC: c_int = -6;

pub const ZARYA_TTS_PARAM_FORMANT_SET: u32 = style::FLAG_FORMANT_SET;
pub const ZARYA_TTS_PARAM_EQ_LOW_SET: u32 = style::FLAG_EQ_LOW_SET;
pub const ZARYA_TTS_PARAM_EQ_PRESENCE_SET: u32 = style::FLAG_EQ_PRESENCE_SET;
pub const ZARYA_TTS_PARAM_EQ_HIGH_SET: u32 = style::FLAG_EQ_HIGH_SET;
pub const ZARYA_TTS_PARAM_BREATH_SET: u32 = style::FLAG_BREATH_SET;
pub const ZARYA_TTS_PARAM_PAUSE_SET: u32 = style::FLAG_PAUSE_SET;
pub const ZARYA_TTS_PARAM_PITCH_SEMITONES_SET: u32 = style::FLAG_PITCH_SEMITONES_SET;

thread_local! {
    static LAST_ERROR: RefCell<CString> =
        RefCell::new(CString::new("").expect("empty CString"));
}

fn set_error(msg: &str) {
    let clean: String = msg
        .chars()
        .map(|c| if c == '\0' { ' ' } else { c })
        .collect();
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = CString::new(clean).unwrap_or_else(|_| CString::new("error").unwrap());
    });
}

fn clear_error() {
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = CString::new("").expect("empty CString");
    });
}

fn map_error(e: SynthError) -> c_int {
    match e {
        SynthError::Cancelled => {
            set_error("cancelled");
            ZARYA_TTS_ERR_CANCELLED
        }
        SynthError::Io(s) => {
            set_error(&s);
            ZARYA_TTS_ERR_IO
        }
        SynthError::Invalid(s) => {
            set_error(&s);
            ZARYA_TTS_ERR_INVALID
        }
        SynthError::Synth(s) => {
            set_error(&s);
            ZARYA_TTS_ERR_SYNTH
        }
    }
}

fn guard_int(f: impl FnOnce() -> c_int) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            set_error("panic inside zarya_tts");
            ZARYA_TTS_ERR_PANIC
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct zarya_tts_params {
    pub struct_size: u32,
    pub voice: *const c_char,
    pub dict_path: *const c_char,
    pub rate: f32,
    pub pitch: f32,
    pub tone: f32,
    pub volume: f32,
    pub chunk_samples: u32,
    pub jobs: u32,
    pub reserved: [u32; 4],
    pub flags: u32,
    pub preset: *const c_char,
    pub persona: *const c_char,
    pub pitch_semitones: f32,
    pub formant_scale: f32,
    pub eq_low_db: f32,
    pub eq_presence_db: f32,
    pub eq_high_db: f32,
    pub breath_db: f32,
    pub pause_scale: f32,
}

/// Exact layout of the 0.1.0 header (accepted for backward compatibility).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct zarya_tts_params_v01 {
    pub struct_size: u32,
    pub voice: *const c_char,
    pub dict_path: *const c_char,
    pub rate: f32,
    pub pitch: f32,
    pub tone: f32,
    pub volume: f32,
    pub chunk_samples: u32,
    pub jobs: u32,
    pub reserved: [u32; 4],
}

impl zarya_tts_params {
    fn zeroed() -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            voice: ptr::null(),
            dict_path: ptr::null(),
            rate: 1.0,
            pitch: 1.0,
            tone: 0.0,
            volume: 1.0,
            chunk_samples: 512,
            jobs: 1,
            reserved: [0; 4],
            flags: 0,
            preset: ptr::null(),
            persona: ptr::null(),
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

pub type zarya_tts_pcm_callback = Option<
    unsafe extern "C" fn(
        samples: *const i16,
        sample_count: usize,
        sample_rate: u32,
        userdata: *mut c_void,
    ) -> c_int,
>;

pub struct zarya_tts_engine {
    inner: Arc<SynthEngine>,
    voice_name: CString,
    pack_version: CString,
}

pub struct zarya_tts_stream {
    engine: Arc<SynthEngine>,
    params: SynthParams,
    cancel: Arc<AtomicBool>,
    busy: Mutex<bool>,
}

unsafe fn read_cstr_opt(raw: *const c_char, field: &str) -> Result<Option<String>, c_int> {
    if raw.is_null() {
        return Ok(None);
    }
    match CStr::from_ptr(raw).to_str() {
        Ok(s) if s.is_empty() => Ok(None),
        Ok(s) => Ok(Some(s.to_string())),
        Err(_) => {
            set_error(&format!("params.{field} is not valid UTF-8"));
            Err(ZARYA_TTS_ERR_INVALID)
        }
    }
}

unsafe fn params_to_rust(p: *const zarya_tts_params) -> Result<SynthParams, c_int> {
    if p.is_null() {
        set_error("params is null");
        return Err(ZARYA_TTS_ERR_INVALID);
    }
    const LEGACY_SIZE: usize = std::mem::size_of::<zarya_tts_params_v01>();
    const CURRENT_SIZE: usize = std::mem::size_of::<zarya_tts_params>();
    let struct_size = ptr::read_unaligned(p as *const u32) as usize;
    if struct_size < LEGACY_SIZE || (struct_size > LEGACY_SIZE && struct_size < CURRENT_SIZE) {
        set_error(
            "params struct_size mismatch (call zarya_tts_params_init; legacy 0.1 layout accepted)",
        );
        return Err(ZARYA_TTS_ERR_INVALID);
    }
    let fields = if struct_size == LEGACY_SIZE {
        let q = ptr::read_unaligned(p as *const zarya_tts_params_v01);
        (
            q.voice,
            q.dict_path,
            q.rate,
            q.pitch,
            q.tone,
            q.volume,
            q.chunk_samples,
            q.jobs,
            ptr::null(),
            ptr::null(),
            0u32,
            0.0f32,
            1.0f32,
            0.0f32,
            0.0f32,
            0.0f32,
            0.0f32,
            1.0f32,
        )
    } else {
        let q = ptr::read_unaligned(p);
        (
            q.voice,
            q.dict_path,
            q.rate,
            q.pitch,
            q.tone,
            q.volume,
            q.chunk_samples,
            q.jobs,
            q.preset,
            q.persona,
            q.flags,
            q.pitch_semitones,
            q.formant_scale,
            q.eq_low_db,
            q.eq_presence_db,
            q.eq_high_db,
            q.breath_db,
            q.pause_scale,
        )
    };
    let (
        voice_ptr,
        dict_ptr,
        rate,
        pitch,
        tone,
        volume,
        chunk_samples,
        jobs,
        preset_ptr,
        persona_ptr,
        flags,
        pitch_semitones,
        formant_scale,
        eq_low_db,
        eq_presence_db,
        eq_high_db,
        breath_db,
        pause_scale,
    ) = fields;
    let voice = match read_cstr_opt(voice_ptr, "voice")? {
        Some(v) => v,
        None => String::new(),
    };
    let dict_path = read_cstr_opt(dict_ptr, "dict_path")?;
    let preset = read_cstr_opt(preset_ptr, "preset")?.unwrap_or_default();
    let persona = read_cstr_opt(persona_ptr, "persona")?.unwrap_or_default();
    Ok(SynthParams {
        voice,
        dict_path,
        preset,
        persona,
        pitch_semitones,
        formant_scale,
        eq_low_db,
        eq_presence_db,
        eq_high_db,
        breath_db,
        pause_scale,
        style_mask: flags,
        rate,
        pitch,
        tone,
        volume,
        chunk_samples: chunk_samples as usize,
        jobs: jobs as usize,
    })
}

#[no_mangle]
pub extern "C" fn zarya_tts_abi_version() -> c_uint {
    ZARYA_TTS_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn zarya_tts_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn zarya_tts_preset_names() -> *const c_char {
    style::default_preset_list_cstr().as_ptr()
}

#[no_mangle]
pub extern "C" fn zarya_tts_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_params_init(out: *mut zarya_tts_params) {
    if out.is_null() {
        return;
    }
    *out = zarya_tts_params::zeroed();
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_params_init_low_latency(out: *mut zarya_tts_params) {
    if out.is_null() {
        return;
    }
    let mut p = zarya_tts_params::zeroed();
    p.chunk_samples = 256;
    *out = p;
}

/// Initialize either published parameter layout without writing beyond the
/// caller's declared allocation. Future larger layouts receive the current prefix.
#[no_mangle]
pub unsafe extern "C" fn zarya_tts_params_init_sized(
    out: *mut c_void,
    size: usize,
    low_latency: c_int,
) -> c_int {
    guard_int(|| {
        clear_error();
        let legacy = std::mem::size_of::<zarya_tts_params_v01>();
        let current = std::mem::size_of::<zarya_tts_params>();
        if out.is_null() || size < legacy || (size > legacy && size < current) {
            set_error("invalid parameter allocation size");
            return ZARYA_TTS_ERR_INVALID;
        }
        let mut p = zarya_tts_params::zeroed();
        if low_latency != 0 {
            p.chunk_samples = 256;
        }
        if size == legacy {
            ptr::write_unaligned(
                out.cast::<zarya_tts_params_v01>(),
                zarya_tts_params_v01 {
                    struct_size: legacy as u32,
                    voice: p.voice,
                    dict_path: p.dict_path,
                    rate: p.rate,
                    pitch: p.pitch,
                    tone: p.tone,
                    volume: p.volume,
                    chunk_samples: p.chunk_samples,
                    jobs: p.jobs,
                    reserved: p.reserved,
                },
            );
        } else {
            ptr::write_unaligned(out.cast::<zarya_tts_params>(), p);
        }
        ZARYA_TTS_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_engine_new(
    pack_dir: *const c_char,
    out_engine: *mut *mut zarya_tts_engine,
) -> c_int {
    guard_int(|| {
        clear_error();
        if out_engine.is_null() {
            set_error("out_engine is null");
            return ZARYA_TTS_ERR_INVALID;
        }
        *out_engine = ptr::null_mut();
        let pack = if pack_dir.is_null() {
            None
        } else {
            match CStr::from_ptr(pack_dir).to_str() {
                Ok(s) if s.is_empty() => None,
                Ok(s) => Some(PathBuf::from(s)),
                Err(_) => {
                    set_error("pack_dir is not valid UTF-8");
                    return ZARYA_TTS_ERR_INVALID;
                }
            }
        };
        let res = match pack {
            Some(p) => SynthEngine::open(&p),
            None => SynthEngine::open_default(),
        };
        match res {
            Ok(engine) => {
                let voice_name = CString::new(engine.voice_name())
                    .unwrap_or_else(|_| CString::new("sonya").unwrap());
                let pack_version =
                    CString::new(engine.version()).unwrap_or_else(|_| CString::new("0").unwrap());
                let handle = Box::new(zarya_tts_engine {
                    inner: Arc::new(engine),
                    voice_name,
                    pack_version,
                });
                *out_engine = Box::into_raw(handle);
                ZARYA_TTS_OK
            }
            Err(e) => map_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_engine_free(engine: *mut zarya_tts_engine) {
    if engine.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(engine));
    }));
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_engine_voice_name(
    engine: *const zarya_tts_engine,
) -> *const c_char {
    if engine.is_null() {
        return ptr::null();
    }
    (*engine).voice_name.as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_engine_pack_version(
    engine: *const zarya_tts_engine,
) -> *const c_char {
    if engine.is_null() {
        return ptr::null();
    }
    (*engine).pack_version.as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_engine_sample_rate(engine: *const zarya_tts_engine) -> u32 {
    if engine.is_null() {
        return 0;
    }
    (*engine).inner.sample_rate()
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_string_free(s: *mut c_char) {
    if s.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        drop(CString::from_raw(s));
    }));
}

#[derive(Clone)]
struct PackMeta {
    name: String,
    language: String,
    sample_rate: u32,
    version: String,
    path: String,
}

fn read_pack_meta(dir: &Path) -> Option<PackMeta> {
    let meta_text = std::fs::read_to_string(dir.join("meta.tsv")).ok()?;
    let mut name = String::new();
    let mut language = "ru".to_string();
    let mut sample_rate = SAMPLE_RATE;
    let mut version = "0.1.0".to_string();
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
                if let Ok(sr) = v.parse::<u32>() {
                    sample_rate = sr;
                }
            }
            "version" => version = v.to_string(),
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
    Some(PackMeta {
        name,
        language,
        sample_rate,
        version,
        path: dir.display().to_string(),
    })
}

fn scan_packs(dir: &Path, out: &mut Vec<PackMeta>) {
    if dir.join("meta.tsv").is_file() {
        if let Some(m) = read_pack_meta(dir) {
            out.push(m);
        }
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("meta.tsv").is_file())
        .collect();
    children.sort();
    for p in children {
        if let Some(m) = read_pack_meta(&p) {
            out.push(m);
        }
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_list_voices(
    pack_root: *const c_char,
    out_json: *mut *mut c_char,
) -> c_int {
    guard_int(|| {
        clear_error();
        if out_json.is_null() {
            set_error("out_json is null");
            return ZARYA_TTS_ERR_INVALID;
        }
        *out_json = ptr::null_mut();
        let mut metas: Vec<PackMeta> = Vec::new();
        if !pack_root.is_null() {
            let root = match CStr::from_ptr(pack_root).to_str() {
                Ok(s) => Path::new(s),
                Err(_) => {
                    set_error("pack_root is not valid UTF-8");
                    return ZARYA_TTS_ERR_INVALID;
                }
            };
            scan_packs(root, &mut metas);
        } else {
            let mut roots: Vec<PathBuf> = Vec::new();
            if let Ok(v) = std::env::var("ZARYA_VOICE_DIR") {
                if !v.is_empty() {
                    roots.push(PathBuf::from(v));
                }
            }
            if let Ok(v) = std::env::var("VOICEGO_VOICES_DIR") {
                if !v.is_empty() {
                    roots.push(PathBuf::from(&v).join("zarya"));
                    roots.push(PathBuf::from(v));
                }
            }
            for root in roots {
                scan_packs(&root, &mut metas);
            }
        }
        metas.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
        metas.dedup_by(|a, b| a.name == b.name && a.path == b.path);
        let mut json = String::from("[");
        for (i, m) in metas.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str("{\"name\":\"");
            json.push_str(&json_escape(&m.name));
            json.push_str("\",\"language\":\"");
            json.push_str(&json_escape(&m.language));
            json.push_str("\",\"sample_rate\":");
            json.push_str(&m.sample_rate.to_string());
            json.push_str(",\"version\":\"");
            json.push_str(&json_escape(&m.version));
            json.push_str("\",\"path\":\"");
            json.push_str(&json_escape(&m.path));
            json.push_str("\"}");
        }
        json.push(']');
        let c = CString::new(json).unwrap_or_else(|_| CString::new("[]").unwrap());
        *out_json = c.into_raw();
        ZARYA_TTS_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_stream_new(
    engine: *const zarya_tts_engine,
    params: *const zarya_tts_params,
    out_stream: *mut *mut zarya_tts_stream,
) -> c_int {
    guard_int(|| {
        clear_error();
        if engine.is_null() || out_stream.is_null() {
            set_error("engine or out_stream is null");
            return ZARYA_TTS_ERR_INVALID;
        }
        *out_stream = ptr::null_mut();
        let rust_params = match params_to_rust(params) {
            Ok(p) => p,
            Err(code) => return code,
        };
        if let Err(e) = (*engine).inner.resolve_style(&rust_params) {
            return map_error(e);
        }
        let handle = Box::new(zarya_tts_stream {
            engine: Arc::clone(&(*engine).inner),
            params: rust_params,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: Mutex::new(false),
        });
        *out_stream = Box::into_raw(handle);
        ZARYA_TTS_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_stream_free(stream: *mut zarya_tts_stream) {
    if stream.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(stream));
    }));
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_stream_cancel(stream: *mut zarya_tts_stream) {
    if stream.is_null() {
        return;
    }
    let st = &*stream;
    if *st.busy.lock().unwrap_or_else(|e| e.into_inner()) {
        st.cancel.store(true, Ordering::Relaxed);
    }
}

struct BusyGuard<'a>(&'a zarya_tts_stream);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self.0.busy.lock().unwrap_or_else(|e| e.into_inner());
        self.0.cancel.store(false, Ordering::Relaxed);
        *busy = false;
    }
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_stream_synthesize(
    stream: *mut zarya_tts_stream,
    text: *const c_char,
    callback: zarya_tts_pcm_callback,
    userdata: *mut c_void,
) -> c_int {
    guard_int(|| {
        clear_error();
        if stream.is_null() || text.is_null() {
            set_error("stream or text is null");
            return ZARYA_TTS_ERR_INVALID;
        }
        let Some(cb_fn) = callback else {
            set_error("callback is null");
            return ZARYA_TTS_ERR_INVALID;
        };
        let text = match CStr::from_ptr(text).to_str() {
            Ok(s) => s,
            Err(_) => {
                set_error("text is not valid UTF-8");
                return ZARYA_TTS_ERR_INVALID;
            }
        };
        let st = &*stream;
        {
            let mut busy = st.busy.lock().unwrap_or_else(|e| e.into_inner());
            if *busy {
                set_error("stream is already synthesizing");
                return ZARYA_TTS_ERR_BUSY;
            }
            st.cancel.store(false, Ordering::Relaxed);
            *busy = true;
        }
        let _guard = BusyGuard(st);
        let sr = st.engine.sample_rate();
        let cancel = Arc::clone(&st.cancel);
        let params = st.params.clone();
        let res = st
            .engine
            .synthesize_with(text, &params, Some(cancel.as_ref()), |chunk| {
                let rc = cb_fn(chunk.as_ptr(), chunk.len(), sr, userdata);
                rc != 0
            });
        match res {
            Ok(()) => ZARYA_TTS_OK,
            Err(e) => map_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn zarya_tts_synthesize(
    engine: *const zarya_tts_engine,
    text: *const c_char,
    params: *const zarya_tts_params,
    callback: zarya_tts_pcm_callback,
    userdata: *mut c_void,
) -> c_int {
    let mut stream: *mut zarya_tts_stream = ptr::null_mut();
    let rc = zarya_tts_stream_new(engine, params, &mut stream);
    if rc != ZARYA_TTS_OK {
        return rc;
    }
    let rc = zarya_tts_stream_synthesize(stream, text, callback, userdata);
    zarya_tts_stream_free(stream);
    rc
}
