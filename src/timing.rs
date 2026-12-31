//! Timing priors for the current speaker, in the index's log-duration units.
//! A short stop closure and a sustained vowel need different tolerances.
use crate::g2p::RAW_PHONE_ALPHABET;
use crate::selector::{is_voiced_raw, is_vowel_raw};
use crate::unitdb::UnitDb;

#[derive(Default, Clone, Copy)]
struct Moments {
    count: u32,
    sum: u64,
    squares: u64,
}

impl Moments {
    fn add(&mut self, length: u8) {
        let x = u64::from(length);
        self.count += 1;
        self.sum += x;
        self.squares += x * x;
    }

    fn estimate(self) -> Option<Estimate> {
        if self.count < 12 {
            return None;
        }
        let count = f64::from(self.count);
        let mean = self.sum as f64 / count;
        let variance = self.squares as f64 / count - mean * mean;
        Some(Estimate {
            center: mean as f32,
            spread: variance.max(0.0).sqrt().clamp(10.0, 27.0) as f32,
        })
    }
}

#[derive(Clone, Copy)]
struct Estimate {
    center: f32,
    spread: f32,
}

#[derive(Default)]
pub(crate) struct Timing {
    bins: Vec<Option<Estimate>>,
}

fn class(c: u8) -> usize {
    match c as char {
        '#' => 0,
        v if is_vowel_raw(v) => 1,
        v if is_voiced_raw(v) => 2,
        _ => 3,
    }
}

fn bin(phone: usize, left: u8, right: u8, long: bool) -> usize {
    ((phone * 2 + usize::from(long)) * 4 + class(left)) * 4 + class(right)
}

impl Timing {
    pub fn from_pack(db: &UnitDb) -> Self {
        let alphabet = RAW_PHONE_ALPHABET.as_bytes();
        let mut bins = vec![Moments::default(); alphabet.len() * 32];
        let mut ids = Vec::new();
        for (phone, &symbol) in alphabet.iter().enumerate() {
            if symbol == b'#' {
                continue;
            }
            // One observation per recorded phone. The full phone's duration
            // is stored with both halves, including short initial closures.
            db.lookup_into(symbol, 0, 0, true, &mut ids);
            for &id in &ids {
                let f = db.rec(id).rec10;
                let (Some(&l), Some(&r)) =
                    (alphabet.get(f[4] as usize), alphabet.get(f[6] as usize))
                else {
                    continue;
                };
                if f[1] > 0 {
                    bins[bin(phone, l, r, f[0] == 1)].add(f[1]);
                }
            }
        }
        Self {
            bins: bins.into_iter().map(Moments::estimate).collect(),
        }
    }

    /// Keep the requested contour and rhythm, bounding the effect of a
    /// context estimate on an intentionally long onset or phrase ending.
    pub fn target(&self, phone: u8, left: u8, right: u8, long: bool, ticks: f32) -> (f32, f32) {
        let index = bin(phone as usize, left, right, long);
        let Some(Some(estimate)) = self.bins.get(index) else {
            return (ticks, 1.0);
        };
        let planned = 50.0 * ticks.ln() - 211.0;
        let correction = (estimate.center - planned).clamp(-18.0, 18.0);
        let scale = (15.0 / estimate.spread).clamp(0.65, 1.45);
        let blend = if long { 0.45 } else { 0.30 };
        (ticks * (correction * blend / 50.0).exp(), scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_contexts_fall_back_and_length_classes_are_independent() {
        let mut stats = Moments::default();
        for _ in 0..11 {
            stats.add(125);
        }
        assert!(stats.estimate().is_none());
        stats.add(130);
        let mut timing = Timing {
            bins: vec![None; 32],
        };
        timing.bins[bin(0, b'm', b'#', false)] = stats.estimate();
        let (ticks, weight) = timing.target(0, b'n', b'#', false, 1200.0);
        assert!(ticks < 1200.0 && ticks > 1050.0 && weight > 1.0);
        for (left, right, long) in [(b'n', b'#', true), (b'#', b'n', false), (b'n', b'a', false)] {
            assert_eq!(timing.target(0, left, right, long, 1200.0), (1200.0, 1.0));
        }
    }
}
