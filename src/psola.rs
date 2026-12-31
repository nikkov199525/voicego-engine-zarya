//! Pitch-synchronous concatenation and TD-PSOLA pitch contour shaping.
//!
//! Unit halves from the same recorded unit are concatenated sample-exactly.
//! Voiced joins use a phase search and a crossfade spanning nearly two
//! cycles. Noise and stop releases use a short overlap without prediction.
//! Pitch adjustments use TD-PSOLA.
//! Hann-windowed source epochs are placed on the target epoch grid and the
//! overlap is normalized with a lower bound on the divisor. Duration is
//! preserved while F0 follows the requested contour.

use crate::simd;

#[derive(Default)]
pub struct JoinScratch {
    weights: Vec<f32>,
    mixed: Vec<i16>,
    adjusted: Vec<i16>,
    splice: Vec<f32>,
}

#[derive(Default)]
pub struct PsolaScratch {
    lp: Vec<f32>,
    bass: Vec<f32>,
    acc: Vec<f32>,
    wsum: Vec<f32>,
    hann: Vec<f32>,
    src_win: Vec<i16>,
    vconf: Vec<f32>,
    periods: Vec<f32>,
    confs: Vec<f32>,
    centers: Vec<f32>,
    proc: Vec<f32>,
    marks: Vec<usize>,
}

#[derive(Clone)]
struct Track {
    periods: Vec<f32>,
    confs: Vec<f32>,
    centers: Vec<f32>,
    hop_orig: f32,
}

impl Track {
    #[inline]
    fn at(&self, sample: f32) -> (f32, f32) {
        if self.centers.is_empty() {
            return (100.0, 0.0);
        }
        let idx = ((sample - self.centers[0]) / self.hop_orig).max(0.0);
        let i0 = idx.floor() as usize;
        if i0 + 1 >= self.centers.len() {
            let last = self.centers.len() - 1;
            return (self.periods[last], self.confs[last]);
        }
        let f = (idx - i0 as f32).clamp(0.0, 1.0);
        (
            self.periods[i0] * (1.0 - f) + self.periods[i0 + 1] * f,
            self.confs[i0] * (1.0 - f) + self.confs[i0 + 1] * f,
        )
    }
}

fn analyze_periods(x: &[i16], sr: u32, sc: &mut PsolaScratch) -> Track {
    let n = x.len();
    let ds = 4usize;
    let fs = sr as f32 / ds as f32;
    let wn = (fs * 0.046).round().max(64.0) as usize;
    let hop_y = (fs * 0.012).round().max(16.0) as usize;
    let default_period = sr as f32 / 205.0;
    let hop_orig = (hop_y * ds) as f32;
    sc.periods.clear();
    sc.confs.clear();
    sc.centers.clear();
    if n < wn * ds {
        return Track {
            periods: vec![default_period],
            confs: vec![0.0],
            centers: vec![0.0],
            hop_orig,
        };
    }
    let yn = n / ds;
    let mut y = vec![0f32; yn];
    for i in 0..yn {
        let p = i * ds;
        y[i] = (x[p] as f32 + x[p + 1] as f32 + x[p + 2] as f32 + x[p + 3] as f32) * 0.25;
    }
    let lag_min = (fs / 500.0).floor().max(3.0) as usize;
    let lag_max = ((fs / 70.0).ceil() as usize).min(wn - 8);
    let mut coefficients = vec![0.0f32; lag_max + 1];
    let rms = (y.iter().map(|&v| v * v).sum::<f32>() / yn.max(1) as f32).sqrt();
    let min_energy = (rms * 0.025).max(4.0).powi(2) * wn as f32;
    let st_max = yn.saturating_sub(wn);
    let mut st = 0usize;
    while st <= st_max {
        let mut mean = 0f32;
        for i in 0..wn {
            mean += y[st + i];
        }
        mean /= wn as f32;
        let mut e0 = 0f32;
        for i in 0..wn {
            let v = y[st + i] - mean;
            e0 += v * v;
        }
        let center = ((st + wn / 2) * ds) as f32;
        if e0 < min_energy {
            sc.periods.push(default_period);
            sc.confs.push(0.0);
            sc.centers.push(center);
        } else {
            for lag in lag_min..=lag_max {
                let mut c = 0f32;
                let mut left_energy = 0.0f32;
                let mut right_energy = 0.0f32;
                for i in 0..(wn - lag) {
                    let a = y[st + i] - mean;
                    let b = y[st + i + lag] - mean;
                    c += a * b;
                    left_energy += a * a;
                    right_energy += b * b;
                }
                coefficients[lag] = c / (left_energy * right_energy + 1.0).sqrt();
            }
            let peaks = (lag_min + 1..lag_max).filter(|&lag| {
                coefficients[lag] >= coefficients[lag - 1]
                    && coefficients[lag] > coefficients[lag + 1]
            });
            let max_peak = peaks
                .clone()
                .map(|lag| coefficients[lag])
                .fold(0.0, f32::max);
            let best_lag = peaks
                .clone()
                .find(|&lag| coefficients[lag] >= 0.9 * max_peak && coefficients[lag] >= 0.48);
            let Some(best_lag) = best_lag else {
                sc.periods.push(default_period);
                sc.confs.push(0.0);
                sc.centers.push(center);
                st += hop_y;
                continue;
            };
            let best_c = coefficients[best_lag];
            let mut period = (best_lag * ds) as f32;
            if best_lag > lag_min && best_lag < lag_max {
                let ym = coefficients[best_lag - 1];
                let yp = coefficients[best_lag + 1];
                let den = ym - 2.0 * best_c + yp;
                let delta = if den.abs() > 1e-9 {
                    0.5 * (ym - yp) / den
                } else {
                    0.0
                };
                let d = delta.clamp(-0.5, 0.5);
                period = (best_lag as f32 + d) * ds as f32;
            }
            sc.periods.push(period);
            sc.confs.push(best_c.max(0.0).min(1.0));
            sc.centers.push(center);
        }
        st += hop_y;
    }
    // Interpolate across gaps. The confidence mask still bypasses unvoiced
    // samples, but the epoch grid must not jump at the edge of a gap.
    let nf = sc.periods.len();
    let mut previous = None;
    for right in (0..nf).filter(|&i| sc.confs[i] > 0.30) {
        let end = sc.periods[right];
        if let Some(left) = previous {
            let start = sc.periods[left];
            for i in left + 1..right {
                let t = (i - left) as f32 / (right - left) as f32;
                sc.periods[i] = start + t * (end - start);
            }
        } else {
            sc.periods[..right].fill(end);
        }
        previous = Some(right);
    }
    if let Some(left) = previous {
        let end = sc.periods[left];
        sc.periods[left + 1..].fill(end);
    }
    // Approximate smoothing of the period track (3-tap).
    if nf > 2 {
        let src_p = sc.periods.clone();
        for i in 1..nf - 1 {
            sc.periods[i] = 0.25 * src_p[i - 1] + 0.5 * src_p[i] + 0.25 * src_p[i + 1];
        }
    }
    Track {
        periods: sc.periods.clone(),
        confs: sc.confs.clone(),
        centers: sc.centers.clone(),
        hop_orig,
    }
}

fn find_epoch(lp: &[f32], center: f32, period: f32, n: usize) -> usize {
    let p = period.max(20.0) as isize;
    let c = center as isize;
    let mut lo = (c - p / 2).max(1);
    let mut hi = (c + p / 2).min(n as isize - 2);
    if lo > hi {
        lo = 1;
        hi = n as isize - 2;
    }
    let mut best = lo;
    let mut best_v = lp[lo as usize];
    for i in (lo + 1)..=hi {
        let v = lp[i as usize];
        if v > best_v {
            best_v = v;
            best = i;
        }
    }
    best as usize
}

/// Track the same point in successive source cycles. A narrow correlation
/// search around the predicted epoch prevents a stronger secondary peak
/// from moving the join to a different phase within a cycle.
fn next_epoch(lp: &[f32], previous: usize, period: f32) -> usize {
    let expected = previous + period.round() as usize;
    let radius = (period * 0.22).round().max(2.0) as usize;
    let half_window = (period * 0.30).round().max(4.0) as usize;
    let first = expected.saturating_sub(radius).max(previous + 1);
    let last = (expected + radius).min(lp.len() - 1);
    if first > last {
        return lp.len();
    }
    let mut best = expected.min(last);
    let mut best_score = f32::NEG_INFINITY;
    for candidate in first..=last {
        let before = half_window.min(previous).min(candidate);
        let after = half_window
            .min(lp.len() - 1 - previous)
            .min(lp.len() - 1 - candidate);
        let mut dot = 0.0;
        let mut a_sq = 0.0;
        let mut b_sq = 0.0;
        for i in (0..=before + after).step_by(2) {
            let a = lp[previous - before + i];
            let b = lp[candidate - before + i];
            dot += a * b;
            a_sq += a * a;
            b_sq += b * b;
        }
        let score = dot / (a_sq * b_sq + 1.0).sqrt()
            - 0.08 * candidate.abs_diff(expected) as f32 / radius as f32;
        if score > best_score {
            best_score = score;
            best = candidate;
        }
    }
    best
}

fn hann_weights(len: usize, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(len);
    if len <= 1 {
        out.push(1.0);
        return;
    }
    let denom = (len - 1) as f32;
    for i in 0..len {
        let v = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / denom).cos();
        out.push(v);
    }
}

/// Estimate a single dominant period (samples) in a short waveform slice.
pub fn estimate_period(slice: &[i16], sr: u32) -> f32 {
    period_and_confidence(slice, sr).0
}

#[derive(Clone, Copy)]
pub(crate) struct EdgeFeatures {
    level: f32,
    roughness: f32,
}

impl EdgeFeatures {
    pub(crate) fn from_pcm(pcm: &[i16], sr: u32, at_start: bool) -> Self {
        let length = ((sr as usize * 7) / 1000).min(pcm.len());
        let edge = if at_start {
            &pcm[..length]
        } else {
            &pcm[pcm.len() - length..]
        };
        let mut energy = 0.0f32;
        let mut difference_energy = 0.0f32;
        for &sample in edge {
            energy += f32::from(sample).powi(2);
        }
        for pair in edge.windows(2) {
            difference_energy += (f32::from(pair[1]) - f32::from(pair[0])).powi(2);
        }
        Self {
            level: (energy / length.max(1) as f32).sqrt().max(64.0),
            roughness: (difference_energy / energy.max(1.0)).sqrt().max(0.02),
        }
    }

    pub(crate) fn distance(self, other: Self) -> f64 {
        let level = (self.level / other.level).ln().abs().min(2.0);
        let roughness = (self.roughness / other.roughness).ln().abs().min(2.0);
        (0.65 * level + 0.35 * roughness) as f64
    }
}

fn period_and_confidence(slice: &[i16], sr: u32) -> (f32, f32) {
    guided_period(slice, sr, None)
}

// A short fragment may have a strong second harmonic or alternating
// pulse amplitudes. Use its recorded edge pitch to resolve close matches.
// Confidence still comes from the PCM, including when a label is stale.
fn guided_period(slice: &[i16], sr: u32, pitch: Option<u8>) -> (f32, f32) {
    let n = slice.len();
    let default = sr as f32 / 205.0;
    if n < (sr as usize / 275).max(16) {
        return (default, 0.0);
    }
    let lag_min = (sr as usize / 500).max(1);
    let lag_max = (sr as usize / 100).min(n * 3 / 5);
    if lag_max <= lag_min {
        return (default, 0.0);
    }
    let energy = slice.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
    if energy < n as f32 * 64.0f32.powi(2) {
        return (default, 0.0);
    }
    let expected = pitch
        .map(|code| (f32::from(code) / 25.0).exp())
        .filter(|hz| (100.0..=500.0).contains(hz))
        .map(|hz| sr as f32 / hz)
        .filter(|p| *p >= lag_min as f32 && *p <= lag_max as f32);
    let mut best_lag = lag_min;
    let mut best_c = -1f32;
    let mut best_score = f32::NEG_INFINITY;
    for lag in lag_min..=lag_max {
        let mut c = 0f32;
        let mut e0 = 0f32;
        let mut e1 = 0f32;
        for i in 0..(n - lag) {
            let a = slice[i] as f32;
            let b = slice[i + lag] as f32;
            c += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let denom = (e0 * e1).sqrt();
        let nc = if denom > 1e-6 { c / denom } else { 0.0 };
        // The second or third pitch multiple can correlate slightly better
        // on a short edge. Prefer the shortest competitive period.
        let bias = if let Some(period) = expected {
            let error = (lag as f32 / period - 1.0).abs();
            0.17 * (error / 0.42).min(1.0)
        } else {
            0.12 * lag as f32 / lag_max as f32
        };
        let score = nc - bias;
        if score > best_score {
            best_score = score;
            best_c = nc;
            best_lag = lag;
        }
    }
    (best_lag as f32, best_c)
}

// A transition to a stop can be periodic only next to the splice. If
// the two full windows disagree, check the last and first two cycles
// against the shorter estimate before classifying it as noise.
fn local_period(x: &[i16], expected: usize, head: bool) -> Option<usize> {
    let radius = expected / 6;
    let length = expected.min(x.len() / 3);
    let mut best = 0.62;
    let mut period = None;
    for lag in expected - radius..=(expected + radius).min(x.len() * 3 / 5) {
        let start = if head { 0 } else { x.len() - length - lag };
        let mut ea = 0.0;
        let mut eb = 0.0;
        let mut dot = 0.0;
        for i in start..start + length {
            let a = f32::from(x[i]);
            let b = f32::from(x[i + lag]);
            ea += a * a;
            eb += b * b;
            dot += a * b;
        }
        let floor = length as f32 * 80.0f32.powi(2);
        let score = dot / ((ea + floor) * (eb + floor)).sqrt();
        if score > best {
            period = Some(lag);
            best = score;
        }
    }
    period
}

/// Predict less than one additional period at an edge, using samples
/// belonging to this segment only. Taper into the prediction before
/// the cut so a small pitch error does not create another hard splice.
fn edge_cycles(x: &[i16], period: usize, pad: usize, reverse: bool, out: &mut Vec<i16>) {
    let len = (2 * period).min(x.len());
    let offset = out.len();
    let at = |i: usize| if reverse { x[i] } else { x[x.len() - 1 - i] };
    for d in (0..pad).rev() {
        out.push(at(period - d - 1));
    }
    let blend = period / 3;
    for i in 0..blend {
        let w = (i + 1) as f32 / (blend + 1) as f32;
        let w = w * w * (3.0 - 2.0 * w);
        out.push((at(i + period) as f32 * (1.0 - w) + at(i) as f32 * w).round() as i16);
    }
    for i in blend..len {
        out.push(at(i));
    }
    if !reverse {
        out[offset..].reverse();
    }
}

/// Retain the fade, phase offset and two cycles of level adjustment.
/// This also bounds the writable part of a streaming sink after a callback.
pub(crate) fn join_history(sr: u32) -> usize {
    (sr.clamp(8000, 96000) as usize * 36 / 1000).max(640)
}

// Search across a whole cycle. Change the position of the splice while
// keeping its width constant, including for nearly opposite phases.
fn voiced_join(
    out: &mut Vec<i16>,
    seg: &[i16],
    pa: usize,
    pb: usize,
    sr: u32,
    sc: &mut JoinScratch,
) {
    let cycle = (pa + pb) / 2;
    let half = pa.min(pb) * 9 / 10;
    sc.adjusted.clear();
    edge_cycles(out, pa, half, false, &mut sc.adjusted);
    let len = sc.adjusted.len();
    edge_cycles(seg, pb, half, true, &mut sc.adjusted);
    let (a, b) = sc.adjusted.split_at(len);
    let last = (cycle * 13 / 10)
        .min(2 * (a.len().min(b.len()) - 2 * half))
        .min(seg.len() / 2);
    let aligned = |shift: usize| {
        let start = a.len() - 2 * half - shift / 2;
        let end = shift.div_ceil(2);
        (&a[start..start + 2 * half], &b[end..end + 2 * half])
    };
    let mut best = 0;
    let mut best_score = f32::NEG_INFINITY;
    let mut corr = 0.0;
    for k in 0..=last {
        let (a, b) = aligned(k);
        let mut ea = 0.0;
        let mut eb = 0.0;
        let mut ab = 0.0;
        for (&x, &y) in a.iter().zip(b).step_by(2) {
            let (x, y) = (x as f32, y as f32);
            ea += x * x;
            eb += y * y;
            ab += x * y;
        }
        let c = ab / (ea * eb + 1.0).sqrt();
        let score = c - 0.06 * (k as f32 / cycle as f32 - 0.62).abs();
        if score > best_score {
            best_score = score;
            best = k;
            corr = c;
        }
    }
    let (x, y) = aligned(best);
    let start = out.len() - half - best / 2;
    let end = half + best.div_ceil(2);
    let rms = |z: &[i16]| {
        (z.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>() / z.len() as f32 + 128.0f32.powi(2))
            .sqrt()
    };
    // Meet at the geometric mean of the local levels. Spread correction
    // over the neighbouring periods on both sides to avoid a gain step.
    let strength = (corr * 1.5).clamp(0.25, 1.0);
    let ratio = 1.0 + ((rms(x) / rms(y)).sqrt().clamp(0.73, 1.38) - 1.0) * strength;
    let gain_a = 1.0 / ratio;
    let gain_b = ratio;
    let width = 2 * half;
    let left = start
        .min(pa * 2)
        .min(join_history(sr).saturating_sub(out.len() - start));
    let right = (seg.len() - end).min(pb * 2);
    let fade = |t: f32| 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
    sc.splice.clear();
    for (i, s) in out[start - left..start].iter().enumerate() {
        sc.splice
            .push(f32::from(*s) * (1.0 + (gain_a - 1.0) * fade(i as f32 / left as f32)));
    }
    for i in 0..width {
        let w = fade(i as f32 / (width - 1) as f32);
        let gain = (1.0 - 2.0 * w * (1.0 - w) * (1.0 - corr.max(0.0)))
            .sqrt()
            .recip();
        let mix = f32::from(x[i]) * (1.0 - w) * gain_a + f32::from(y[i]) * w * gain_b;
        sc.splice.push(mix * gain);
    }
    for (i, &s) in seg[end..end + right].iter().enumerate() {
        sc.splice
            .push(f32::from(s) * (1.0 + (gain_b - 1.0) * fade(1.0 - i as f32 / right as f32)));
    }
    // Apply peak control before converting back to integer samples. The
    // blend must never introduce a new peak above either adjacent recording.
    let peak = out[start - left..]
        .iter()
        .chain(&seg[..end + right])
        .map(|s| s.unsigned_abs())
        .max()
        .unwrap_or(0)
        .clamp(1, 32767);
    let offset = start - left;
    out.resize(offset + sc.splice.len(), 0);
    crate::style::write_pcm(&mut sc.splice, &mut out[offset..], sr, peak as f32);
    out.extend_from_slice(&seg[end + right..]);
}

/// Join a selected unit segment into the output buffer.
/// `paired` means the segment continues the previous recorded unit exactly.
pub fn join_segment(out: &mut Vec<i16>, seg: &[i16], sr: u32, paired: bool, sc: &mut JoinScratch) {
    join_with_pitch(out, seg, sr, paired, None, sc)
}

pub(crate) fn join_with_pitch(
    out: &mut Vec<i16>,
    seg: &[i16],
    sr: u32,
    paired: bool,
    pitch: Option<[u8; 2]>,
    sc: &mut JoinScratch,
) {
    if seg.is_empty() {
        return;
    }
    if paired || out.is_empty() || seg.len() < 8 || out.len() < 8 {
        out.extend_from_slice(seg);
        return;
    }
    let analysis = (sr.clamp(8000, 96000) as usize * 18) / 1000;
    let tail = &out[out.len().saturating_sub(analysis)..];
    let head = &seg[..seg.len().min(analysis)];
    let (p_tail, tail_conf) = guided_period(tail, sr, pitch.map(|p| p[0]));
    let (p_head, head_conf) = guided_period(head, sr, pitch.map(|p| p[1]));
    let periodic = tail_conf > 0.55
        && head_conf > 0.55
        && p_tail.min(p_head) >= 8.0
        && p_tail.max(p_head) <= 1.42 * p_tail.min(p_head);
    let min_overlap = (sr as usize / 1000).max(4);
    let periods = if periodic {
        Some((p_tail as usize, p_head as usize))
    } else if tail_conf.min(head_conf) > 0.35
        && tail_conf.max(head_conf) > 0.72
        && p_tail.min(p_head) >= 10.0
    {
        let guess = p_tail.min(p_head) as usize;
        local_period(tail, guess, false)
            .zip(local_period(head, guess, true))
            .filter(|&(pa, pb)| pa.max(pb) <= sr as usize / 100)
    } else {
        None
    };
    if let Some((pa, pb)) = periods {
        voiced_join(out, seg, pa, pb, sr, sc);
        return;
    }
    let ov = min_overlap.min(out.len() / 2).min(seg.len() / 2);
    let tail_w = &out[out.len() - ov..];
    let in_w = &seg[..ov];
    let mut ea = 0.0;
    let mut eb = 0.0;
    let mut dot = 0.0;
    for (&x, &y) in tail_w.iter().zip(in_w) {
        let a = f32::from(x);
        let b = f32::from(y);
        ea += a * a;
        eb += b * b;
        dot += a * b;
    }
    let corr = (dot / (ea * eb + 1.0).sqrt()).clamp(0.0, 1.0);
    sc.weights.clear();
    sc.weights.reserve(ov);
    let denom = (ov - 1).max(1) as f32;
    for i in 0..ov {
        let t = i as f32 / denom;
        // Complementary raised-cosine weights have zero slope at both ends.
        let w = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
        sc.weights.push(w);
    }
    let start = out.len() - ov;
    sc.mixed.clear();
    sc.mixed.resize(ov, 0i16);
    simd::crossfade_i16(&mut sc.mixed, tail_w, in_w, &sc.weights);
    // A linear crossfade between unrelated waveforms loses up to 3 dB.
    // Restore the energy through the overlap while preserving both endpoints.
    if corr < 0.95 {
        let peak = sc.mixed.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f32;
        let input_peak = tail_w
            .iter()
            .chain(in_w)
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap_or(0) as f32;
        let max_gain = (input_peak / peak.max(1.0)).max(1.0);
        for (sample, &w) in sc.mixed.iter_mut().zip(&sc.weights) {
            let gain = (1.0 - 2.0 * w * (1.0 - w) * (1.0 - corr))
                .sqrt()
                .recip()
                .min(max_gain);
            *sample = (*sample as f32 * gain).round() as i16;
        }
    }
    out.truncate(start);
    out.extend_from_slice(&sc.mixed);
    out.extend_from_slice(&seg[ov..]);
}

/// Pitch-preserving waveform similarity overlap-add. The target length is
/// exact, including at rates where suitable shorter/longer units are absent.
pub fn time_scale_into(x: &[i16], sr: u32, rate: f32, out: &mut Vec<i16>) {
    scale_timeline(x, sr, rate, None, out);
}

/// Keep the leading and trailing silence at the requested reading rate.
/// The extra time needed to articulate a letter belongs to the sound itself.
pub(crate) fn scale_character(
    x: &[i16],
    sr: u32,
    rate: f32,
    user_rate: f32,
    speech: std::ops::Range<usize>,
    out: &mut Vec<i16>,
) {
    scale_timeline(x, sr, rate, Some((speech, user_rate)), out);
}

// Correlation alone rates a faint remnant of a consonant as highly as
// the original attack. Use the energy mismatch to break that ambiguity.
fn overlap_score(dot: f64, a: f64, b: f64, distance: usize, search: usize) -> f64 {
    let norm = (a * b + 1.0).sqrt();
    let level = (2.0 * norm / (a + b + 2.0)).min(1.0);
    dot / norm - 0.18 * (1.0 - level) - 0.035 * distance as f64 / search.max(1) as f64
}

/// Rank offsets on a low-pass, quarter-rate grid, then refine at half and
/// full rate. This leaves enough budget to compare every sample at the cut.
fn align_overlap(
    tail: &[i16],
    input: &[i16],
    expected: usize,
    last_source: usize,
    search: usize,
) -> usize {
    let lo = expected.saturating_sub(search);
    let hi = (expected + search).min(last_source);
    let mut best = expected;
    for step in [4usize, 2, 1] {
        let radius = if step == 4 { search } else { 3 * step };
        let start = best.saturating_sub(radius).max(lo);
        let end = (best + radius).min(hi);
        let mut score_max = f64::NEG_INFINITY;
        let sum = |chunk: &[i16]| chunk.iter().map(|&x| i32::from(x)).sum::<i32>() as f64;
        for offset in (start..=end).step_by(step).chain(std::iter::once(expected)) {
            let incoming = &input[offset..offset + tail.len()];
            let mut dot = 0.0;
            let mut ea = 0.0;
            let mut eb = 0.0;
            for (a, b) in tail.chunks_exact(step).zip(incoming.chunks_exact(step)) {
                let (a, b) = (sum(a), sum(b));
                dot += a * b;
                ea += a * a;
                eb += b * b;
            }
            let score = overlap_score(dot, ea, eb, offset.abs_diff(expected), search);
            if score > score_max {
                best = offset;
                score_max = score;
            }
        }
    }
    best
}

/// A short name has few voiced periods. Check every possible phase to
/// avoid losing a brief onset or release in the coarse search.
fn align_short(
    tail: &[i16],
    input: &[i16],
    expected: usize,
    last_source: usize,
    search: usize,
) -> usize {
    let mut best = expected;
    let mut score_max = f64::NEG_INFINITY;
    for offset in expected.saturating_sub(search)..=(expected + search).min(last_source) {
        let mut dot = 0.0;
        let mut ea = 0.0;
        let mut eb = 0.0;
        for i in (0..tail.len()).step_by(2) {
            let a = f64::from(tail[i]);
            let b = f64::from(input[offset + i]);
            dot += a * b;
            ea += a * a;
            eb += b * b;
        }
        // A low-energy onset beside a pause is easy to skip. When
        // searching every phase, keep the full normalized correlation.
        let score =
            dot / (ea * eb + 1.0).sqrt() - 0.01 * offset.abs_diff(expected) as f64 / search as f64;
        if score > score_max {
            best = offset;
            score_max = score;
        }
    }
    best
}

fn scale_timeline(
    x: &[i16],
    sr: u32,
    rate: f32,
    character: Option<(std::ops::Range<usize>, f32)>,
    out: &mut Vec<i16>,
) {
    out.clear();
    if x.is_empty() {
        return;
    }
    let rate = if rate.is_finite() {
        rate.clamp(0.4, 4.0)
    } else {
        1.0
    };
    let target = ((x.len() as f64 / rate as f64).round() as usize).max(1);
    if target == x.len() && character.is_none() {
        out.extend_from_slice(x);
        return;
    }
    let window = (sr as usize / 40).max(8).min(x.len()).min(target);
    if window < 8 || window == target || window == x.len() {
        for i in 0..target {
            let pos = i as f64 * (x.len() - 1) as f64 / (target - 1).max(1) as f64;
            let lo = pos as usize;
            let hi = (lo + 1).min(x.len() - 1);
            let frac = (pos - lo as f64) as f32;
            out.push((x[lo] as f32 * (1.0 - frac) + x[hi] as f32 * frac).round() as i16);
        }
        return;
    }
    let hop = window / 2;
    let search = (sr as usize / 200).max(1);
    let last_source = x.len() - window;
    let last_target = target - window;
    let short = character.is_some();
    let speech_timing = character.and_then(|(speech, user_rate)| {
        let start = speech.start as f64 / user_rate as f64;
        let end = target as f64 - (x.len() - speech.end) as f64 / user_rate as f64;
        (end - start > window as f64).then_some((speech, start, end, user_rate as f64))
    });
    out.reserve(target);
    out.extend_from_slice(&x[..window]);
    let mut pos = 0;
    while pos < last_target {
        pos = (pos + hop).min(last_target);
        let overlap = out.len() - pos;
        let expected = if let Some((speech, start, end, user_rate)) = &speech_timing {
            let center = (pos + window / 2) as f64;
            let source = if center < *start {
                center * user_rate
            } else if center > *end {
                x.len() as f64 - (target as f64 - center) * user_rate
            } else {
                speech.start as f64 + (center - start) * speech.len() as f64 / (end - start)
            };
            (source - (window / 2) as f64).round() as usize
        } else {
            (pos as f64 * last_source as f64 / last_target as f64).round() as usize
        };
        let expected = if pos == last_target {
            last_source
        } else {
            expected.min(last_source)
        };
        let best = if pos == last_target {
            last_source
        } else if short {
            align_short(&out[pos..], x, expected, last_source, search)
        } else {
            align_overlap(&out[pos..], x, expected, last_source, search)
        };
        let mut dot = 0.0f64;
        let mut left_energy = 0.0f64;
        let mut right_energy = 0.0f64;
        let mut input_peak = 1.0f32;
        let mut mixed_peak = 1.0f32;
        for i in 0..overlap {
            let a = out[pos + i] as f32;
            let b = x[best + i] as f32;
            dot += f64::from(a) * f64::from(b);
            left_energy += f64::from(a).powi(2);
            right_energy += f64::from(b).powi(2);
            input_peak = input_peak.max(a.abs()).max(b.abs());
            let t = i as f32 / (overlap - 1).max(1) as f32;
            let w = 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
            let mix = a * (1.0 - w) + b * w;
            mixed_peak = mixed_peak.max(mix.abs());
            out[pos + i] = mix.round() as i16;
        }
        // A low-correlation overlap otherwise introduces a brief dip in
        // loudness. Preserve the expected waveform energy through the join.
        let correlation = (dot / (left_energy * right_energy + 1.0).sqrt()).clamp(0.0, 1.0) as f32;
        let max_gain = (input_peak / mixed_peak).max(1.0);
        if correlation < 0.85 && max_gain > 1.0 {
            for i in 0..overlap {
                let t = i as f32 / (overlap - 1).max(1) as f32;
                let w = 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
                let gain = (1.0 - 2.0 * w * (1.0 - w) * (1.0 - correlation))
                    .sqrt()
                    .recip()
                    .min(max_gain);
                out[pos + i] = (out[pos + i] as f32 * gain).round() as i16;
            }
        }
        out.extend_from_slice(&x[best + overlap..best + window]);
    }
}

/// Remove isolated sample discontinuities while preserving ordinary
/// consonant transients and voiced waveform cycles.
pub fn smooth_impulses(buf: &mut [i16]) {
    if buf.len() < 12 {
        return;
    }
    let rms = (buf.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / buf.len() as f64).sqrt();
    let threshold = (0.9 * rms).max(900.0);
    let mut i = 5;
    while i + 5 < buf.len() {
        let diff = (buf[i] as i32 - buf[i - 1] as i32).abs() as f64;
        if diff > threshold {
            let neighbouring = (i - 4..=i + 4)
                .filter(|&j| j != i)
                .map(|j| (buf[j] as i32 - buf[j - 1] as i32).abs() as f64)
                .sum::<f64>()
                / 8.0;
            if diff > 4.0 * (neighbouring + 1.0) {
                let a = buf[i - 3] as f32;
                let b = buf[i + 3] as f32;
                for j in 1..6 {
                    let t = j as f32 / 6.0;
                    let gain = 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
                    buf[i - 3 + j] = (a * (1.0 - gain) + b * gain).round() as i16;
                }
                i += 5;
            }
        }
        i += 1;
    }
}

/// Bring the PCM to zero at a real utterance boundary to avoid a click when
/// it starts or ends immediately on an audio device.
pub fn fade_edges(buf: &mut [i16], sr: u32, fade_in: bool, fade_out: bool) {
    let n = (sr as usize * 3 / 1000).min(buf.len() / 2);
    if n < 2 {
        return;
    }
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        let gain = 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
        if fade_in {
            buf[i] = (buf[i] as f32 * gain).round() as i16;
        }
        if fade_out {
            let j = buf.len() - 1 - i;
            buf[j] = (buf[j] as f32 * gain).round() as i16;
        }
    }
}
const ENVELOPE_GAIN_LIMIT: f32 = 1.65;

/// Apply a time-varying pitch multiplier `factor(time_sec)` using TD-PSOLA.
/// Duration is preserved; returns the shaped buffer (reuses `sc` buffers).
pub fn apply_pitch_contour<F: Fn(f64) -> f32>(
    x: &[i16],
    sr: u32,
    factor: F,
    sc: &mut PsolaScratch,
) -> Vec<i16> {
    let mut out = Vec::new();
    contour_core(
        x,
        sr,
        |ts, _src, _base| factor(ts).clamp(0.5, 2.0),
        sc,
        false,
        ENVELOPE_GAIN_LIMIT,
        &mut out,
    );
    out
}

/// A relative user adjustment preserves the contour of selected speech.
pub(crate) fn shift_pitch_into(
    x: &[i16],
    sr: u32,
    multiplier: f32,
    sc: &mut PsolaScratch,
    out: &mut Vec<i16>,
) {
    if multiplier == 1.0 {
        out.clear();
        out.extend_from_slice(x);
    } else {
        let multiplier = multiplier.clamp(0.5, 2.0);
        // Near a full octave up, overlapping cycles can lose more than
        // half their energy. Allow the local RMS follower to recover the
        // lost level on voiced spans without boosting the whole phrase.
        let lift = ((multiplier - 1.25) / 0.75).clamp(0.0, 1.0);
        let max_gain = ENVELOPE_GAIN_LIMIT + (3.2 - ENVELOPE_GAIN_LIMIT) * lift;
        contour_core(x, sr, |_, _, _| multiplier, sc, true, max_gain, out);
    }
}

/// Target absolute F0 shaping: `target(time_sec, base_f0)` returns desired Hz.
/// The source pitch track is flattened toward the target contour while
/// preserving duration; `base_f0` is the calibrated voice baseline.
pub fn apply_pitch_contour_abs<F: Fn(f64, f32) -> f32>(
    x: &[i16],
    sr: u32,
    target: F,
    sc: &mut PsolaScratch,
) -> Vec<i16> {
    let mut out = Vec::new();
    apply_pitch_contour_abs_into(x, sr, target, sc, &mut out);
    out
}

/// Same as [`apply_pitch_contour_abs`] but writes into a reusable buffer,
/// avoiding a per-phrase output allocation.
pub fn apply_pitch_contour_abs_into<F: Fn(f64, f32) -> f32>(
    x: &[i16],
    sr: u32,
    target: F,
    sc: &mut PsolaScratch,
    out: &mut Vec<i16>,
) {
    contour_core(
        x,
        sr,
        |ts, src_f0, base_f0| {
            let want = target(ts, base_f0);
            want / src_f0.max(1.0)
        },
        sc,
        true,
        ENVELOPE_GAIN_LIMIT,
        out,
    );
}

// Extract the low harmonics over a fraction of the local cycle. Two
// symmetric passes leave the pulse positions unchanged.
fn bass_track(x: &[i16], track: &Track, filtered: &mut Vec<f32>) {
    let n = x.len();
    let mut prefix = vec![0.0f64; n + 1];
    filtered.resize(n, 0.0);
    for pass in 0..2 {
        for i in 0..n {
            prefix[i + 1] = prefix[i]
                + if pass == 0 {
                    x[i] as f64
                } else {
                    filtered[i] as f64
                };
        }
        for i in 0..n {
            let radius = track.at(i as f32).0 * 0.17;
            let rad = radius as usize;
            let lo = i.saturating_sub(rad);
            let hi = (i + rad + 1).min(n);
            // Interpolate widths to avoid a step when the tracked period
            // crosses an integer number of samples.
            let mean = |a: usize, b: usize| ((prefix[b] - prefix[a]) / (b - a) as f64) as f32;
            let a = mean(lo, hi);
            let b = mean(lo.saturating_sub(1), (hi + 1).min(n));
            filtered[i] = a + radius.fract() * (b - a);
        }
    }
}

fn interpolate<T: Copy + Into<f32>>(x: &[T], pos: f32) -> f32 {
    let i = pos as usize;
    if pos < 0.0 || i >= x.len() {
        return 0.0;
    }
    let a = x[i].into();
    let b = x[(i + 1).min(x.len() - 1)].into();
    a + (pos - i as f32) * (b - a)
}

fn contour_core<F: Fn(f64, f32, f32) -> f32>(
    x: &[i16],
    sr: u32,
    factor: F,
    sc: &mut PsolaScratch,
    always: bool,
    max_gain: f32,
    out: &mut Vec<i16>,
) {
    let n = x.len();
    if n < 512 {
        out.clear();
        out.extend_from_slice(x);
        return;
    }
    if !always {
        let mut any_change = false;
        for k in 0..=20 {
            let t = (n * k / 20) as f64 / sr as f64;
            if (factor(t, 200.0, 200.0) - 1.0).abs() > 0.015 {
                any_change = true;
                break;
            }
        }
        if !any_change {
            out.clear();
            out.extend_from_slice(x);
            return;
        }
    }
    let track = analyze_periods(x, sr, sc);
    let mut any_voiced = false;
    for i in 0..track.periods.len() {
        if track.confs[i] > 0.25 {
            any_voiced = true;
            break;
        }
    }
    if !any_voiced {
        out.clear();
        out.extend_from_slice(x);
        return;
    }
    // Voice base F0 for sonya (Hz): target contours are shaped around this
    // neutral pitch; `params.pitch` scales it globally.
    let base_f0 = 215.0f32;
    // Low-passed waveform for epoch picking.
    sc.lp.resize(n, 0f32);
    let mut y = 0f32;
    for i in 0..n {
        y += 0.22 * (x[i] as f32 - y);
        sc.lp[i] = y;
    }
    // Smoothed voiced confidence per sample.
    sc.vconf.resize(n, 0f32);
    for i in 0..n {
        let (_, c) = track.at(i as f32);
        sc.vconf[i] = ((c - 0.35) / 0.30).clamp(0.0, 1.0);
    }
    let decay = 1.0 - (-1.0 / (0.0025 * sr as f32)).exp();
    let mut smooth = sc.vconf.first().copied().unwrap_or(0.0);
    for i in 0..n {
        smooth += decay * (sc.vconf[i] - smooth);
        sc.vconf[i] = smooth;
    }
    smooth = sc.vconf[n - 1];
    for confidence in sc.vconf.iter_mut().rev() {
        smooth += decay * (*confidence - smooth);
        *confidence = smooth;
    }
    sc.bass.clear();
    sc.acc.clear();
    sc.acc.resize(n, 0.0);
    sc.wsum.clear();
    sc.wsum.resize(n, 0.0);
    // Generate the source and output pulse trains per voiced region. The
    // first output epoch is anchored to the source; noise-only spans keep
    // their original waveform and no synthetic epoch crosses a long gap.
    let mut region = 0;
    while region < n {
        while region < n && sc.vconf[region] < 0.30 {
            sc.vconf[region] = 0.0;
            region += 1;
        }
        if region == n {
            break;
        }
        let start = region;
        while region < n && sc.vconf[region] >= 0.30 {
            region += 1;
        }
        let end = region;
        let (period, _) = track.at(start as f32);
        if end - start < period as usize {
            sc.vconf[start..end].fill(0.0);
            continue;
        }
        sc.marks.clear();
        let first = find_epoch(&sc.lp, start as f32 + 0.5 * period, period, n).max(start);
        if first >= end {
            sc.vconf[start..end].fill(0.0);
            continue;
        }
        sc.marks.push(first);
        let mut previous = first;
        while previous < end {
            let (period, _) = track.at(previous as f32);
            let next = next_epoch(
                &sc.lp,
                previous,
                period.clamp(sr as f32 / 550.0, sr as f32 / 65.0),
            );
            if next >= end {
                break;
            }
            sc.marks.push(next);
            previous = next;
        }
        // Fade only at the two boundaries of a voiced run. At low pitch
        // the overlap of two consecutive windows can approach zero even
        // inside a sustained vowel. Reintroducing the input there adds a
        // second, unshifted pulse between every pair of output epochs.
        let mut t = first as f32;
        let mut last = first;
        let mut mark_index = 0usize;
        while t < end as f32 {
            let ts = t / sr as f32;
            let (period, _conf) = track.at(t);
            let per = period.clamp(sr as f32 / 550.0, sr as f32 / 65.0);
            let src_f0 = sr as f32 / per;
            // The one-octave slider is relative to the neutral voice.
            // A selected fragment can already be higher or lower than
            // that voice. Leave room for both corrections when following
            // an absolute target, especially across a change of unit.
            let fac = factor(ts as f64, src_f0, base_f0).clamp(0.25, 4.0);
            let hop = (per / fac).max(16.0);
            while mark_index + 1 < sc.marks.len()
                && (sc.marks[mark_index + 1] as f32 - t).abs()
                    < (sc.marks[mark_index] as f32 - t).abs()
            {
                mark_index += 1;
            }
            let epoch = sc.marks[mark_index];
            let mix = ((0.75 - fac) * 4.0).clamp(0.0, 1.0);
            let widen = mix * mix * (3.0 - 2.0 * mix);
            let center = t.floor() as usize;
            last = center;
            // When raising pitch toward an octave, adjacent source
            // cycles overlap in opposite phase and cancel their fundamental.
            // Restore it on the target grid, leaving the upper band in place.
            let lift = (fac - 1.25).clamp(0.0, 0.70);
            if widen > 0.0 || lift > 0.0 {
                if sc.bass.is_empty() {
                    bass_track(x, &track, &mut sc.bass);
                }
                // Follow the longer output cycle in the low band. Stretching
                // the entire waveform by this amount also shifts the formants.
                // Keep the upper band close to its native sampling interval
                // and taper it before the adjacent source pulse enters.
                let half = (per * (1.0 + widen * (1.0 / fac - 1.0))).round() as usize;
                let dst = center.saturating_sub(half);
                let limit = (center + half + 1).min(n);
                hann_weights(half * 2 + 1, &mut sc.hann);
                let fraction = t.fract() * widen.max((lift * 10.0).min(1.0));
                for i in dst..limit {
                    let rel = i as f32 - center as f32 - fraction;
                    let w = sc.hann[i + half - center];
                    let delta = rel * (1.0 - 0.045 * widen);
                    let pos = epoch as f32 + delta;
                    let s = interpolate(x, pos);
                    let bass = interpolate(&sc.bass, pos);
                    let shifted = interpolate(&sc.bass, epoch as f32 + rel * fac);
                    let sample = if lift > 0.0 {
                        s + lift * (shifted - 0.8 * bass)
                    } else {
                        let edge = ((1.0 - delta.abs() / per) * 2.0).clamp(0.0, 1.0);
                        let taper = edge * edge * (3.0 - 2.0 * edge);
                        // Compensate for the low pass in the part of a long
                        // cycle where the upper band has already tapered out.
                        1.25 * widen * shifted + (s - widen * bass) * (1.0 - widen * (1.0 - taper))
                    };
                    sc.acc[i] += w * sample;
                    sc.wsum[i] += w;
                }
                t += hop;
                continue;
            }
            let wlen = ((2.0 * per).round() as usize).clamp(16, sr as usize / 25);
            let half = wlen / 2;
            hann_weights(wlen, &mut sc.hann);
            let dst = center.saturating_sub(half);
            let skip = half.saturating_sub(center);
            let len = (wlen - skip).min(n - dst);
            sc.src_win.clear();
            sc.src_win.resize(len, 0);
            let offset = half - skip;
            let pad = offset.saturating_sub(epoch).min(len);
            let from = epoch.saturating_sub(offset);
            let count = (len - pad).min(n - from);
            sc.src_win[pad..pad + count].copy_from_slice(&x[from..from + count]);
            simd::mix_add_f32_and_wsum(
                &mut sc.acc[dst..dst + len],
                &mut sc.wsum[dst..dst + len],
                &sc.src_win,
                &sc.hann[skip..skip + len],
            );
            t += hop;
        }
        let fade = (sr as usize / 300).min((end - start) / 2);
        for i in 0..fade {
            let gain = i as f32 / fade as f32;
            sc.vconf[start + i] *= gain;
            sc.vconf[end - 1 - i] *= gain;
        }
        for i in start..first {
            sc.vconf[i] *= (sc.wsum[i] * 4.0).min(1.0);
        }
        for i in last..end {
            sc.vconf[i] *= (sc.wsum[i] * 4.0).min(1.0);
        }
    }
    // Measure the blend before quantizing. Preserve the local envelope of
    // the source, compensating for uneven overlap energy on voiced cycles.
    sc.proc.clear();
    sc.proc.reserve(n);
    for i in 0..n {
        let dry = x[i] as f32;
        let w = sc.wsum[i];
        let v = if w > 0.0 {
            dry + sc.vconf[i] * (sc.acc[i] / w.max(0.65) - dry)
        } else {
            dry
        };
        sc.proc.push(v);
    }
    match_envelope(x, &mut sc.proc, &sc.vconf, sr, max_gain, &mut sc.acc);
    out.resize(n, 0);
    crate::style::write_pcm(&mut sc.proc, out, sr, 32767.0);
}

fn match_envelope(
    input: &[i16],
    output: &mut [f32],
    voiced: &[f32],
    sr: u32,
    max_gain: f32,
    gains: &mut Vec<f32>,
) {
    let n = input.len();
    let radius = (sr as usize * 7 / 1000).max(2).min(n - 1);
    let mut dry_sq: f64 = input[..=radius].iter().map(|&v| f64::from(v).powi(2)).sum();
    let mut wet_sq: f64 = output[..=radius]
        .iter()
        .map(|&v| f64::from(v).powi(2))
        .sum();
    let noise_floor = (radius * 2 + 1) as f64 * 64.0 * 64.0;
    gains.resize(n, 1.0);
    for i in 0..n {
        if i > 0 {
            if i + radius < n {
                dry_sq += f64::from(input[i + radius]).powi(2);
                wet_sq += f64::from(output[i + radius]).powi(2);
            }
            if i > radius {
                dry_sq -= f64::from(input[i - radius - 1]).powi(2);
                wet_sq -= f64::from(output[i - radius - 1]).powi(2);
            }
        }
        let ratio =
            ((dry_sq.max(0.0) + noise_floor) / (wet_sq.max(0.0) + noise_floor)).sqrt() as f32;
        gains[i] = 1.0 + voiced[i] * (ratio.clamp(0.65, max_gain) - 1.0);
    }
    let step = 1.0 - (-1.0 / (0.008 * sr as f32)).exp();
    let mut smooth = gains[0];
    for i in 0..n {
        smooth += step * (gains[i] - smooth);
        output[i] *= smooth;
    }
}

/// Apply linear gain, spectral tilt and clamp; in-place.
pub fn apply_tone_gain(buf: &mut [i16], gain: f32, tone: f32) {
    if tone.abs() > 1e-4 {
        let a = 1.0 - (tone.abs() * 0.85).min(0.95);
        let mut lp = 0f32;
        for s in buf.iter_mut() {
            let v = *s as f32;
            lp += a * (v - lp);
            let out = if tone > 0.0 {
                // brighten: emphasize high frequencies
                v + tone * (v - lp)
            } else {
                // soften: mix toward low-pass
                lp + (1.0 - (-tone)) * (v - lp) * 0.5
            };
            *s = out.round().clamp(-32768.0, 32767.0) as i16;
        }
    }
    simd::apply_gain_i16(buf, gain);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, f0: f32, sr: f32) -> Vec<i16> {
        (0..n)
            .map(|i| ((2.0 * std::f32::consts::PI * f0 * i as f32 / sr).sin() * 12000.0) as i16)
            .collect()
    }

    #[test]
    fn join_aligned_keeps_level() {
        let sr = 22050;
        let a = sine(2000, 200.0, sr as f32);
        let b = sine(2000, 200.0, sr as f32);
        let mut out = Vec::new();
        let mut sc = JoinScratch::default();
        join_segment(&mut out, &a, sr, false, &mut sc);
        join_segment(&mut out, &b, sr, false, &mut sc);
        assert!(out.len() > 3800);
        let peak = out.iter().map(|&x| (x as i32).abs()).max().unwrap_or(0);
        assert!(peak < 20000 && peak > 8000, "peak {peak}");
    }

    #[test]
    fn pitch_hint_resolves_ambiguous_harmonics_but_cannot_voice_silence() {
        let sr = 22050;
        let mut x = sine(396, 420.0, sr as f32);
        for (s, fundamental) in x.iter_mut().zip(sine(396, 210.0, sr as f32)) {
            *s += fundamental / 10;
        }
        let raw = estimate_period(&x, sr);
        let hint = (25.0 * 210.0_f32.ln()).round() as u8;
        let (period, confidence) = guided_period(&x, sr, Some(hint));
        assert!(raw < 60.0);
        assert!((period - 105.0).abs() <= 1.0 && confidence > 0.95);
        for bad in [0, 20, 255] {
            assert_eq!(guided_period(&x, sr, Some(bad)).0, raw);
        }
        assert_eq!(guided_period(&[0; 396], sr, Some(hint)).1, 0.0);
        let mut original = x.clone();
        let mut out = x.clone();
        original.extend_from_slice(&x);
        join_with_pitch(
            &mut out,
            &x,
            sr,
            true,
            Some([hint, hint]),
            &mut JoinScratch::default(),
        );
        assert_eq!(out, original);
    }

    #[test]
    fn pitch_estimator_prefers_one_cycle_over_an_alternating_pair() {
        let mut x = sine(400, 245.0, 22050.0);
        for (i, s) in x.iter_mut().enumerate() {
            if i % 180 < 90 {
                *s = (*s as f32 * 0.88) as i16;
            }
        }
        assert!((estimate_period(&x, 22050) - 90.0).abs() <= 1.0);
        assert_eq!(period_and_confidence(&[2; 400], 22050).1, 0.0);
    }

    #[test]
    fn joins_keep_cycle_energy_for_every_incoming_phase() {
        let mut sc = JoinScratch::default();
        let sr = 22050;
        let period = 105;
        let wave = sine(period * 13, 210.0, sr as f32);
        let energy = |x: &[i16]| x.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
        let original = energy(&wave[..period]);
        for phase in 0..period {
            let mut out = wave[..12 * period].to_vec();
            let incoming = &wave[phase..phase + 12 * period];
            join_segment(&mut out, incoming, sr, false, &mut sc);
            assert!(out.len() >= 22 * period);
            for win in out[9 * period..15 * period].windows(period).step_by(7) {
                let ratio = energy(win) / original;
                assert!(
                    (0.93..1.07).contains(&ratio),
                    "phase {phase}, ratio {ratio}"
                );
            }
            assert!(out.iter().all(|s| s.unsigned_abs() <= 12000));
        }
    }

    #[test]
    fn changing_sample_rate_respects_stream_history_and_peak() {
        let mut sc = JoinScratch::default();
        for sr in [8000, 16000, 22050, 44100, 48000, 96000] {
            let n = 2 * join_history(sr);
            let mut x = sine(n, 105.0, sr as f32);
            let before = x.clone();
            let cut = n - join_history(sr);
            let mut incoming = sine(n, 112.0, sr as f32);
            for s in &mut incoming {
                *s *= 2;
            }
            join_segment(&mut x, &incoming, sr, false, &mut sc);
            assert_eq!(x[..cut], before[..cut]);
            assert!(x.iter().all(|s| s.unsigned_abs() <= 24000));
            assert!(x.ends_with(&incoming[cut..]));
        }
    }

    #[test]
    fn paired_samples_and_unvoiced_releases_survive_the_join() {
        let mut scratch = JoinScratch::default();
        let release = [
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 18000, -17000, 200, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut x = vec![0; 400];
        join_segment(&mut x, &release, 22050, false, &mut scratch);
        assert!(x.ends_with(&release[12..]));
        let mut original = x.clone();
        original.extend_from_slice(&release);
        join_segment(&mut x, &release, 22050, true, &mut scratch);
        assert_eq!(x, original);
    }

    #[test]
    fn voiced_join_smooths_a_level_change() {
        let sr = 22050;
        let mut out = sine(2205, 200.0, sr as f32);
        let incoming: Vec<_> = sine(2205, 200.0, sr as f32)
            .into_iter()
            .map(|s| s / 2)
            .collect();
        let mut scratch = JoinScratch::default();
        join_segment(&mut out, &incoming, sr, false, &mut scratch);
        let rms = |samples: &[i16]| {
            (samples.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>() / samples.len() as f32)
                .sqrt()
        };
        assert!(rms(&out[2205..2315]) > 1.15 * rms(&incoming[..110]));
        assert_eq!(&out[out.len() - 300..], &incoming[incoming.len() - 300..]);
    }

    #[test]
    fn relative_pitch_keeps_the_recorded_contour_at_unity() {
        let mut x = sine(4400, 240.0, 22050.0);
        x.extend(sine(4400, 160.0, 22050.0));
        let mut scratch = PsolaScratch::default();
        let mut out = vec![1; 16];
        shift_pitch_into(&x, 22050, 1.0, &mut scratch, &mut out);
        assert_eq!(out, x);
        shift_pitch_into(&x, 22050, 1.2, &mut scratch, &mut out);
        assert_eq!(out.len(), x.len());
        assert_ne!(out, x);
    }

    #[test]
    fn absolute_pitch_reaches_the_same_low_note_from_different_source_units() {
        let mut sc = PsolaScratch::default();
        for sr in [16000, 22050, 44100] {
            for source in [160.0, 260.0] {
                let x = sine(sr as usize / 2, source, sr as f32);
                let out = apply_pitch_contour_abs(&x, sr, |_, _| 86.0, &mut sc);
                assert_eq!(out.len(), x.len());
                let core = &out[x.len() / 4..x.len() * 3 / 4];
                let cycles = core.windows(2).filter(|p| p[0] <= 0 && p[1] > 0).count();
                assert!(
                    (20..=23).contains(&cycles),
                    "{sr} Hz from {source}: {cycles}"
                );
            }
        }
    }

    #[test]
    fn raising_an_octave_does_not_cancel_the_fundamental() {
        for sr in [16000, 22050, 44100] {
            let x = sine(sr as usize / 2, 200.0, sr as f32);
            let mut out = Vec::new();
            shift_pitch_into(&x, sr, 2.0, &mut PsolaScratch::default(), &mut out);
            let core = &out[x.len() / 4..x.len() * 3 / 4];
            let cycles = core.windows(2).filter(|p| p[0] <= 0 && p[1] > 0).count();
            assert!((98..=102).contains(&cycles), "{sr} Hz: {cycles}");
            let rms = (core.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / core.len() as f64)
                .sqrt();
            let source_rms = 12000.0 / 2.0_f64.sqrt();
            assert!((0.9..=1.1).contains(&(rms / source_rms)), "{sr} Hz: {rms}");
        }
    }

    #[test]
    fn lowering_an_octave_does_not_restore_the_input_between_pulses() {
        let mut sc = PsolaScratch::default();
        let mut out = Vec::new();
        for sr in [16000, 22050, 44100] {
            let period = sr as usize / 210;
            let x = sine(period * 80, sr as f32 / period as f32, sr as f32);
            for (ratio, cycles) in [(0.5, 2.0), (0.625, 1.6), (0.8, 1.25)] {
                shift_pitch_into(&x, sr, ratio, &mut sc, &mut out);
                assert_eq!(out.len(), x.len());
                let core = &out[period * 10..period * 70];
                let similarity = |lag: usize| {
                    let (mut aa, mut ab, mut bb) = (0.0, 0.0, 0.0);
                    for (&a, &b) in core.iter().zip(&core[lag..]) {
                        let (a, b) = (f64::from(a), f64::from(b));
                        aa += a * a;
                        ab += a * b;
                        bb += b * b;
                    }
                    ab / (aa * bb).sqrt()
                };
                let lag = (period as f32 * cycles).round() as usize;
                let target = similarity(lag);
                let original = similarity(period);
                assert!(
                    target > 0.95 && target - original > 0.2,
                    "{sr} Hz at {ratio}: target {target}, input {original}"
                );
            }
        }
    }

    #[test]
    fn lowering_an_octave_keeps_the_high_resonance_near_its_source_band() {
        for sr in [16000, 22050] {
            let period = sr as usize / 210;
            let phase = std::f64::consts::TAU / period as f64;
            let x: Vec<_> = (0..period * 80)
                .map(|i| {
                    let t = i as f64 * phase;
                    (7000.0 * t.sin() + 2500.0 * (10.0 * t).sin()) as i16
                })
                .collect();
            let mut out = Vec::new();
            shift_pitch_into(&x, sr, 0.5, &mut PsolaScratch::default(), &mut out);
            let core = &out[period * 10..period * 70];
            let magnitude = |harmonic: f64| {
                let mut re = 0.0;
                let mut im = 0.0;
                for (i, &v) in core.iter().enumerate() {
                    let t = i as f64 * phase * harmonic;
                    re += t.cos() * f64::from(v);
                    im += t.sin() * f64::from(v);
                }
                2.0 * re.hypot(im) / core.len() as f64
            };
            assert!(magnitude(0.5) > 3000.0);
            // The nearest output harmonics bracket the resonance. Measure
            // the band, allowing for the new harmonic spacing.
            let band = |center: f64| {
                (-60..=60)
                    .map(|i| magnitude(center + i as f64 / 60.0).powi(2))
                    .sum::<f64>()
                    .sqrt()
            };
            assert!(
                band(10.0) > 700.0 && band(10.0) > 2.0 * band(5.0),
                "{sr} Hz: original band {}, shifted band {}",
                band(10.0),
                band(5.0)
            );
        }
    }

    #[test]
    fn deep_shift_preserves_gaps_and_does_not_reuse_previous_epochs() {
        let mut sc = PsolaScratch::default();
        let mut out = Vec::new();
        let mut x = sine(6000, 243.0, 22050.0);
        x.resize(11000, 0);
        x.extend(sine(6000, 173.0, 22050.0));
        shift_pitch_into(&x, 22050, 0.5, &mut sc, &mut out);
        assert!(out[7000..10000].iter().all(|&s| s == 0));
        assert!(out.iter().all(|&s| s.unsigned_abs() < 24000));
        shift_pitch_into(&[0; 3200], 22050, 0.5, &mut sc, &mut out);
        assert_eq!(out, [0; 3200]);
    }

    #[test]
    fn alignment_refines_to_a_sample_and_keeps_quiet_frames_in_place() {
        let x = sine(900, 187.0, 22050.0);
        for expected in [190, 201, 218] {
            assert_eq!(align_overlap(&x[207..482], &x, expected, 625, 42), 207);
        }
        assert_eq!(align_overlap(&[0; 20], &[0; 64], 21, 44, 13), 21);
    }

    #[test]
    fn psola_raises_pitch_and_keeps_duration() {
        let sr = 22050;
        let x = sine(22050, 200.0, sr as f32);
        let mut sc = PsolaScratch::default();
        let out = apply_pitch_contour(&x, sr, |_| 1.25, &mut sc);
        assert_eq!(out.len(), x.len());
        let mut crossings = 0;
        for i in 1..out.len() {
            if out[i - 1] < 0 && out[i] >= 0 {
                crossings += 1;
            }
        }
        let f = crossings as f32 * sr as f32 / out.len() as f32;
        assert!(f > 220.0 && f < 280.0, "f0 {f}");
    }

    #[test]
    fn overlap_prefers_a_matching_attack_to_a_quiet_copy() {
        let pulse = [40, -110, 75, 120, -150, 90, 130, -40, 100, -60, 170, -130];
        let mut input = vec![0; 48];
        input[4..16].copy_from_slice(&pulse.map(|x| x / 10));
        input[28..40].copy_from_slice(&pulse);
        assert_eq!(align_overlap(&pulse, &input, 4, 36, 32), 28);
        assert_eq!(align_overlap(&[0; 12], &[0; 48], 4, 36, 32), 4);
    }

    #[test]
    fn time_scale_controls_duration_without_resampling_pitch() {
        let sr = 22050;
        let input = sine(sr as usize, 205.0, sr as f32);
        let mut output = Vec::new();
        for rate in [0.6, 1.0, 1.47, 2.0, 4.0] {
            time_scale_into(&input, sr, rate, &mut output);
            assert_eq!(
                output.len(),
                (input.len() as f64 / rate as f64).round() as usize
            );
            let crossings = output.windows(2).filter(|s| s[0] < 0 && s[1] >= 0).count();
            let measured = crossings as f32 * sr as f32 / output.len() as f32;
            assert!(
                (190.0..220.0).contains(&measured),
                "rate {rate}: {measured} Hz"
            );
        }
    }

    #[test]
    fn extending_a_letter_preserves_the_padding_at_playback_rate() {
        let pad = 2866;
        let mut input = vec![0; pad];
        input.extend(sine(4400, 210.0, 22050.0));
        let end = input.len();
        input.resize(end + pad, 0);
        let mut out = Vec::new();
        for rate in [1.0, 1.5] {
            scale_character(&input, 22050, rate * 0.8, rate, pad..end, &mut out);
            assert_eq!(
                out.len(),
                (input.len() as f32 / (rate * 0.8)).round() as usize
            );
            let expected = (pad as f32 / rate).round() as usize;
            let first = out.iter().position(|v| v.unsigned_abs() > 200).unwrap();
            let last = out
                .iter()
                .rev()
                .position(|v| v.unsigned_abs() > 200)
                .unwrap();
            assert!(first.abs_diff(expected) < 330, "{first}");
            assert!(last.abs_diff(expected) < 330, "{last}");
        }
    }

    #[test]
    fn isolated_impulse_is_smoothed_and_edges_end_at_zero() {
        let mut buf = vec![1000i16; 400];
        buf[200] = 26000;
        smooth_impulses(&mut buf);
        assert!(buf.iter().all(|&s| s == 1000));
        fade_edges(&mut buf, 22050, true, true);
        assert_eq!(buf[0], 0);
        assert_eq!(*buf.last().unwrap(), 0);
        assert_eq!(buf[200], 1000);
    }
}
