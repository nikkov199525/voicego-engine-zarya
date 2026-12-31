//! Zarya TTS engine library — clean-room Russian unit-selection synthesizer.
//!
//! Runtime loads external voice packs (metadata + unit database + 16-bit PCM
//! sample cache). It ships no voice data. Public API: [`synth::SynthEngine`],
//! [`synth::SynthParams`], [`synth::SynthError`] and the stable C ABI in
//! `ffi` (`zarya_tts_*`).

pub mod characters;
mod english;
pub mod ffi;
pub mod g2p;
mod path_selection;
pub mod psola;
pub mod selector;
pub mod simd;
pub mod stress_index;
pub mod style;
pub mod synth;
mod timing;
pub mod unitdb;

pub use style::StyleConfig;
pub use synth::{SynthEngine, SynthError, SynthParams, SAMPLE_RATE};
