use speech_bridge::{Settings, Synthesizer};
use std::ffi::{c_char, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

type Callback = unsafe extern "C" fn(*mut c_void, *const i16, usize) -> i32;

pub struct Handle {
    engine: Engine,
    cancel: Arc<AtomicBool>,
    busy: Mutex<bool>,
}

unsafe fn utf8<'a>(s: *const c_char) -> Option<&'a str> {
    if s.is_null() {
        return None;
    }
    CStr::from_ptr(s).to_str().ok()
}

/// # Safety
/// Both arguments must point to valid NUL-terminated UTF-8 strings for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn tts_open(root: *const c_char, id: *const c_char) -> *mut Handle {
    catch_unwind(|| {
        let engine = Engine::open(utf8(root)?.as_ref(), utf8(id)?).ok()?;
        Some(Box::into_raw(Box::new(Handle {
            engine,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: Mutex::new(false),
        })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// Strings must be valid NUL-terminated UTF-8. fd must remain open throughout the call.
#[cfg(target_os = "android")]
#[no_mangle]
pub unsafe extern "C" fn tts_open_asset(
    root: *const c_char, id: *const c_char, fd: i32, offset: u64, size: u64,
) -> *mut Handle {
    use std::os::fd::BorrowedFd;
    if fd < 0 { return ptr::null_mut(); }
    catch_unwind(|| {
        let file = BorrowedFd::borrow_raw(fd).try_clone_to_owned().ok()?.into();
        let engine = Engine::open_asset(utf8(root)?.as_ref(), utf8(id)?, file, offset, size).ok()?;
        Some(Box::into_raw(Box::new(Handle {
            engine,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: Mutex::new(false),
        })))
    }).ok().flatten().unwrap_or(ptr::null_mut())
}

/// # Safety
/// The handle must be null or a live handle from tts_open with no remaining concurrent users.
#[no_mangle]
pub unsafe extern "C" fn tts_close(handle: *mut Handle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// # Safety
/// The handle must be null or live for the duration of this call. Concurrent synthesis is allowed.
#[no_mangle]
pub unsafe extern "C" fn tts_cancel(handle: *const Handle) {
    if let Some(handle) = handle.as_ref() {
        if *handle.busy.lock().unwrap_or_else(|e| e.into_inner()) {
            handle.cancel.store(true, Ordering::Release);
        }
    }
}

/// # Safety
/// The handle must be live and unused by other synthesis calls. Text and preset must be valid
/// NUL-terminated UTF-8 strings. The callback and its data must remain valid until return.
#[no_mangle]
pub unsafe extern "C" fn tts_speak(
    handle: *const Handle,
    text: *const c_char,
    rate: f32,
    pitch: f32,
    volume: f32,
    preset: *const c_char,
    callback: Option<Callback>,
    data: *mut c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let (Some(handle), Some(text), Some(preset), Some(callback)) =
            (handle.as_ref(), utf8(text), utf8(preset), callback)
        else {
            return -1;
        };
        {
            let mut active = handle.busy.lock().unwrap_or_else(|e| e.into_inner());
            if *active { return -1; }
            handle.cancel.store(false, Ordering::Release);
            *active = true;
        }
        struct Active<'a>(&'a Handle);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                let mut active = self.0.busy.lock().unwrap_or_else(|e| e.into_inner());
                self.0.cancel.store(false, Ordering::Release);
                *active = false;
            }
        }
        let _active = Active(handle);
        let settings = Settings {
            rate,
            pitch,
            volume,
            preset,
        };
        let result = handle
            .engine
            .speak(text, settings, handle.cancel.clone(), |pcm| {
                callback(data, pcm.as_ptr(), pcm.len()) == 0
            });
        if handle.cancel.load(Ordering::Acquire) {
            1
        } else if result.is_err() {
            -1
        } else {
            0
        }
    }))
    .unwrap_or(-1)
}

