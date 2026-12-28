use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
pub const SAMPLE_RATE: u32 = 22050;
pub const CHUNK: usize = 512;

pub struct Settings<'a> {
    pub rate: f32,
    pub pitch: f32,
    pub volume: f32,
    pub preset: &'a str,
}

pub trait Synthesizer: Sized {
    fn open(root: &Path, id: &str) -> Result<Self, String>;
    #[cfg(target_os = "android")]
    fn open_asset(
        root: &Path,
        id: &str,
        file: std::fs::File,
        offset: u64,
        size: u64,
    ) -> Result<Self, String>;
    fn render(
        &self,
        text: &str,
        settings: Settings<'_>,
        cancel: Arc<AtomicBool>,
        send: impl FnMut(&[i16]) -> bool,
    ) -> Result<(), String>;

    fn speak(
        &self,
        text: &str,
        settings: Settings<'_>,
        cancel: Arc<AtomicBool>,
        mut emit: impl FnMut(&[i16]) -> bool,
    ) -> Result<(), String> {
        let Settings {
            rate,
            pitch,
            volume,
            preset,
        } = settings;
        if ![rate, pitch, volume].iter().all(|v| v.is_finite()) {
            return Err("Invalid speech parameters".into());
        }
        let rate = rate.clamp(0.4, 4.0);
        let pitch = pitch.clamp(0.5, 2.0);
        let volume = volume.clamp(0.0, 1.0);
        let send = |pcm: &[i16]| {
            if cancel.load(Ordering::Acquire) || !emit(pcm) {
                cancel.store(true, Ordering::Release);
                return false;
            }
            true
        };
        self.render(
            text,
            Settings {
                rate,
                pitch,
                volume,
                preset,
            },
            cancel.clone(),
            send,
        )
    }
}

#[macro_export]
macro_rules! export_engine {
    ($engine:ty) => {
        type Engine = $engine;
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../bridge/src/ffi.rs"));
    };
}
