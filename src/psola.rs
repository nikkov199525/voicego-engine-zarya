//! Pitch-synchronous concatenation and TD-PSOLA pitch contour shaping.
//!
//! Unit halves from the same recorded unit are concatenated sample-exactly.
//! Different units are joined with period-aligned overlap-add: the incoming
//! segment is phase-aligned to the outgoing tail by normalized correlation and
//! blended with a COLA crossfade (linear when phases correlate, equal-power
//! otherwise). Sentence-level pitch contours are applied with TD-PSOLA:
//! Hann-windowed source epochs are placed on the target epoch grid and the
//! window weights are normalized, so duration is preserved while F0 follows
//! the requested contour.

use crate::simd;

#[derive(Default)]
pub struct JoinScratch {
    weights: Vec<f32>,
    mixed: Vec<i16>,
}

#[derive(Default)]
pub struct PsolaScratch {
    lp: Vec<f32>,
    acc: Vec<f32>,
    wsum: Vec<f32>,
    hann: Vec<f32>,
    src_win: Vec<i16>,
    vconf: Vec<f32>,
    periods: Vec<f32>,
    confs: Vec<f32>,
    centers: Vec<f32>,
    proc: Vec<i16>,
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
    let wn = 256usize;
    let hop_y = 64usize;
    let hop_orig = (hop_y * ds) as f32;
    sc.periods.clear();
    sc.confs.clear();
    sc.centers.clear();
    if n < wn * ds {
        return Track {
            periods: vec![100.0],
            confs: vec![0.0],
            centers: vec![0.0],
            hop_orig: 256.0,
        };
    }
    let yn = n / ds;
    let mut y = vec![0f32; yn];
    for i in 0..yn {
        let p = i * ds;
        y[i] = (x[p] as f32 + x[p + 1] as f32 + x[p + 2] as f32 + x[p + 3] as f32) * 0.25;
    }
    let fs = sr as f32 / ds as f32;
    let _ = fs;
    let lag_min = 14usize;
    let lag_max = 96usize;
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
        if e0 < 1.0 {
            sc.periods.push(100.0);
            sc.confs.push(0.0);
            sc.centers.push(center);
        } else {
            let mut best_lag = lag_min;
            let mut best_c = -1f32;
            for lag in lag_min..=lag_max.min(wn - 8) {
                let mut c = 0f32;
                for i in 0..(wn - lag) {
                    c += (y[st + i] - mean) * (y[st + i + lag] - mean);
                }
                c /= e0;
                if c > best_c {
                    best_c = c;
                    best_lag = lag;
                }
            }
            let mut period = (best_lag * ds) as f32;
            if best_lag > lag_min && best_lag + 1 <= lag_max.min(wn - 8) {
                let ac = |lag: usize| -> f32 {
                    let mut c = 0f32;
                    for i in 0..(wn - lag) {
                        c += (y[st + i] - mean) * (y[st + i + lag] - mean);
                    }
                    c / e0
                };
                let ym = ac(best_lag - 1);
                let yp = ac(best_lag + 1);
                let den = ym - 2.0 * best_c + yp;
                let delta = if den.abs() > 1e-9 {
                    0.5 * (ym - yp) / den
                } else {
                    0.0
                };
                let d = delta.clamp(-0.5, 0.5);
                period = ((best_lag as f32 + d) * ds as f32).clamp(30.0, 400.0);
            }
            sc.periods.push(period);
            sc.confs.push(best_c.max(0.0).min(1.0));
            sc.centers.push(center);
        }
        st += hop_y;
    }
    // Fill unvoiced frames with nearest voiced period and smooth confidence.
    let nf = sc.periods.len();
    let mut last_voiced = 100.0f32;
    for i in 0..nf {
        if sc.confs[i] > 0.30 {
            last_voiced = sc.periods[i];
        } else if last_voiced > 0.0 {
            sc.periods[i] = last_voiced;
        }
    }
    let mut next_voiced = last_voiced;
    for i in (0..nf).rev() {
        if sc.confs[i] > 0.30 {
            next_voiced = sc.periods[i];
        } else {
            sc.periods[i] = next_voiced;
        }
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
    let _ = sr;
    let n = slice.len();
    if n < 80 {
        return 80.0;
    }
    let lag_min = 40usize;
    let lag_max = 180usize.min(n - 8);
    if lag_max <= lag_min {
        return 80.0;
    }
    let mut best_lag = 80usize;
    let mut best_c = -1f32;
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
        if nc > best_c {
            best_c = nc;
            best_lag = lag;
        }
    }
    best_lag as f32
}

/// Join a selected unit segment into the output buffer.
/// `paired` means the segment continues the previous recorded unit exactly.
pub fn join_segment(out: &mut Vec<i16>, seg: &[i16], sr: u32, paired: bool, sc: &mut JoinScratch) {
    if seg.is_empty() {
        return;
    }
    if paired || out.is_empty() || seg.len() < 160 || out.len() < 320 {
        out.extend_from_slice(seg);
        return;
    }
    let tail = &out[out.len().saturating_sub(400)..];
    let head = &seg[..seg.len().min(400)];
    let mut p_tail = estimate_period(tail, sr);
    let p_head = estimate_period(head, sr);
    if (p_tail / p_head - 1.0).abs() > 0.5 {
        p_tail = p_head;
    }
    let ov = ((p_tail * 0.35).round() as usize).clamp(24, 48);
    let ov = ov.min(out.len() / 2).min(seg.len() / 2);
    if ov < 16 {
        out.extend_from_slice(seg);
        return;
    }
    // Find the incoming phase offset maximizing normalized correlation with
    // the outgoing tail window.
    let tail_w = &out[out.len() - ov..];
    let max_shift = ov.min(seg.len() - ov);
    let mut best_s = 0usize;
    let mut best_c = -2f32;
    for s in 0..=max_shift {
        let win = &seg[s..s + ov];
        let mut dot = 0f32;
        let mut e0 = 0f32;
        let mut e1 = 0f32;
        for i in 0..ov {
            let a = tail_w[i] as f32;
            let b = win[i] as f32;
            dot += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let denom = (e0 * e1).sqrt();
        let c = if denom > 1e-6 { dot / denom } else { 0.0 };
        if c > best_c {
            best_c = c;
            best_s = s;
        }
    }
    // Only skip into the incoming segment for a strongly periodic alignment;
    // otherwise keep its onset intact (important for plosives/unvoiced starts).
    if best_c < 0.55 || best_s > ov / 2 {
        best_s = 0;
        let mut dot = 0f32;
        let mut e0 = 0f32;
        let mut e1 = 0f32;
        for i in 0..ov {
            let a = tail_w[i] as f32;
            let b = seg[i] as f32;
            dot += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let denom = (e0 * e1).sqrt();
        best_c = if denom > 1e-6 { dot / denom } else { 0.0 };
    }
    let in_w = &seg[best_s..best_s + ov];
    sc.weights.clear();
    sc.weights.reserve(ov);
    let denom = (ov - 1).max(1) as f32;
    let aligned = best_c > 0.5;
    for i in 0..ov {
        let t = i as f32 / denom;
        // aligned signals: equal-gain crossfade; incoherent: equal-power
        let w = if aligned {
            t
        } else {
            (t * std::f32::consts::FRAC_PI_2).sin()
        };
        sc.weights.push(w);
    }
    let start = out.len() - ov;
    let old_end = out.len();
    // crossfade into tail region using dst alias via temporary? We can compute
    // directly from old tail + in_w without aliasing.
    sc.mixed.clear();
    sc.mixed.resize(ov, 0i16);
    simd::crossfade_i16(&mut sc.mixed, tail_w, in_w, &sc.weights);
    out.truncate(start);
    out.extend_from_slice(&sc.mixed);
    let _ = old_end;
    out.extend_from_slice(&seg[best_s + ov..]);
}

/// Apply a time-varying pitch multiplier `factor(time_sec)` using TD-PSOLA.
/// Duration is preserved; returns the shaped buffer (reuses `sc` buffers).
pub fn apply_pitch_contour<F: Fn(f64) -> f32>(
    x: &[i16],
    sr: u32,
    factor: F,
    sc: &mut PsolaScratch,
) -> Vec<i16> {
    let mut out = Vec::new();
    contour_core(x, sr, |ts, _src, _base| factor(ts), sc, false, &mut out);
    out
}

/// Target absolute F0 shaping: `target(time_sec, base_f0)` returns desired Hz.
/// The source pitch track is flattened toward the target contour while
/// preserving duration; `base_f0` is the phrase's voiced median F0.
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
        out,
    );
}

fn contour_core<F: Fn(f64, f32, f32) -> f32>(
    x: &[i16],
    sr: u32,
    factor: F,
    sc: &mut PsolaScratch,
    always: bool,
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
    let base_f0 = 205.0f32;
    // Low-passed waveform for epoch picking.
    sc.lp.resize(n, 0f32);
    let mut y = 0f32;
    for i in 0..n {
        y += 0.22 * (x[i] as f32 - y);
        sc.lp[i] = y;
    }
    // Smoothed voiced confidence per sample (binary voiced mask).
    sc.vconf.resize(n, 0f32);
    for i in 0..n {
        let (_, c) = track.at(i as f32);
        sc.vconf[i] = if c > 0.25 { 1.0 } else { 0.0 };
    }
    let mut smooth = sc.vconf.first().copied().unwrap_or(0.0);
    for i in 0..n {
        smooth += 0.02 * (sc.vconf[i] - smooth);
        sc.vconf[i] = smooth;
    }
    sc.acc.clear();
    sc.acc.resize(n, 0.0);
    sc.wsum.clear();
    sc.wsum.resize(n, 0.0);
    let mut t = 0f32;
    let hi_bound = n as f32;
    let mut safety = 0usize;
    while t < hi_bound && safety < n {
        safety += 1;
        let ts = t / sr as f32;
        let (period, _conf) = track.at(t);
        let per = period.clamp(40.0, 320.0);
        let src_f0 = sr as f32 / per;
        let fac = factor(ts as f64, src_f0, base_f0).clamp(0.5, 2.0);
        let hop = (per / fac).max(16.0);
        let epoch = find_epoch(&sc.lp, t, per, n);
        let wlen = ((per * 2.0).round() as usize).clamp(48, 640);
        let half = wlen / 2;
        hann_weights(wlen, &mut sc.hann);
        sc.src_win.clear();
        sc.src_win.resize(wlen, 0);
        for i in 0..wlen {
            let si = epoch as isize - half as isize + i as isize;
            if si >= 0 && (si as usize) < n {
                sc.src_win[i] = x[si as usize];
            }
        }
        let out_start = t - half as f32;
        // Batch the valid window range through the runtime-dispatched SIMD
        // overlap-add kernel (scalar fallback when unsupported).
        let mut i0 = 0usize;
        while i0 < wlen && out_start + (i0 as f32) < 0.0 {
            i0 += 1;
        }
        let mut i1 = wlen;
        while i1 > i0 && out_start + ((i1 - 1) as f32) >= hi_bound {
            i1 -= 1;
        }
        if i0 < i1 {
            let base = (out_start + i0 as f32) as usize;
            let len = i1 - i0;
            if base + len <= n {
                simd::mix_add_f32_and_wsum(
                    &mut sc.acc[base..base + len],
                    &mut sc.wsum[base..base + len],
                    &sc.src_win[i0..i1],
                    &sc.hann[i0..i1],
                );
            } else {
                for i in i0..i1 {
                    let oi = (out_start + i as f32) as usize;
                    if oi < n {
                        let w = sc.hann[i];
                        sc.acc[oi] += sc.src_win[i] as f32 * w;
                        sc.wsum[oi] += w;
                    }
                }
            }
        }
        t += hop;
    }
    sc.proc.clear();
    sc.proc.reserve(n);
    for i in 0..n {
        let w = sc.wsum[i];
        let p = if w > 1e-4 {
            (sc.acc[i] / w).round().clamp(-32768.0, 32767.0) as i16
        } else {
            x[i]
        };
        sc.proc.push(p);
    }
    out.clear();
    out.reserve(n);
    for i in 0..n {
        let c = sc.vconf[i];
        let v = x[i] as f32 * (1.0 - c) + sc.proc[i] as f32 * c;
        out.push(v.round().clamp(-32768.0, 32767.0) as i16);
    }
    // Preserve overall loudness.
    let (mut e_in, mut e_out) = (0f64, 0f64);
    for i in 0..n {
        e_in += (x[i] as f64) * (x[i] as f64);
        e_out += (out[i] as f64) * (out[i] as f64);
    }
    if e_out > 1.0 && e_in > 1.0 {
        let gain = ((e_in / e_out).sqrt() as f32).clamp(0.5, 2.0);
        if (gain - 1.0).abs() > 0.01 {
            simd::apply_gain_i16(out, gain);
        }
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
}
