use speech_bridge::{CHUNK, SAMPLE_RATE};
use std::path::Path;
use zarya_tts::{SynthEngine, SynthParams};
struct VoiceEngine(SynthEngine);

impl Synthesizer for VoiceEngine {
    fn open(root: &Path, id: &str) -> Result<Self, String> {
        if id != "sonya" {
            return Err("Unknown Zarya voice".into());
        }
        let voice = SynthEngine::open(&root.join(id)).map_err(|e| e.to_string())?;
        let rate = voice.sample_rate();
        if rate != SAMPLE_RATE {
            return Err(format!("Unexpected sample rate: {rate}"));
        }
        Ok(Self(voice))
    }

    #[cfg(target_os = "android")]
    fn open_asset(
        root: &Path,
        id: &str,
        file: std::fs::File,
        offset: u64,
        size: u64,
    ) -> Result<Self, String> {
        if id != "sonya" || size == 0 || size % 2 != 0 {
            return Err("Invalid Zarya asset".into());
        }
        let voice = SynthEngine::open_with_sample_range(&root.join(id), file, offset, size)
            .map_err(|e| e.to_string())?;
        if voice.sample_rate() != SAMPLE_RATE {
            return Err("Unexpected sample rate".into());
        }
        Ok(Self(voice))
    }

    fn render(
        &self,
        text: &str,
        settings: Settings<'_>,
        cancel: Arc<AtomicBool>,
        send: impl FnMut(&[i16]) -> bool,
    ) -> Result<(), String> {
        let Settings {
            rate,
            pitch,
            volume,
            preset,
        } = settings;
        let engine = &self.0;
        let params = SynthParams {
            rate,
            pitch,
            volume,
            preset: preset.into(),
            chunk_samples: CHUNK,
            ..SynthParams::default()
        };
        engine
            .synthesize_with(text, &params, Some(&cancel), send)
            .map_err(|e| e.to_string())
    }
}
speech_bridge::export_engine!(VoiceEngine);
