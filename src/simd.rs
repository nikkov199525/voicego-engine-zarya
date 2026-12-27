//! Runtime-dispatched small kernels (AVX2 / SSE2 / NEON / scalar).
//!
//! Hot audio paths use these helpers for PSOLA overlap-add, crossfades and
//! gain. Dispatch is selected once per call via CPU feature detection; the
//! scalar path is always available as reference and for tests.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Scalar,
    Sse2,
    Avx2,
    Neon,
}

pub fn backend() -> Backend {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            return Backend::Avx2;
        }
        return Backend::Sse2;
    }
    #[cfg(target_arch = "aarch64")]
    {
        return Backend::Neon;
    }
    #[allow(unreachable_code)]
    Backend::Scalar
}

pub fn backend_name() -> &'static str {
    match backend() {
        Backend::Scalar => "scalar",
        Backend::Sse2 => "sse2",
        Backend::Avx2 => "avx2",
        Backend::Neon => "neon",
    }
}

/// dst[i] += src[i] as f32 * w[i] for min(len).
pub fn mix_add_f32(dst: &mut [f32], src: &[i16], w: &[f32]) {
    let n = dst.len().min(src.len()).min(w.len());
    if n == 0 {
        return;
    }
    match backend() {
        Backend::Avx2 => unsafe { mix_add_avx2(dst, src, w, n) },
        Backend::Sse2 => unsafe { mix_add_sse2(dst, src, w, n) },
        Backend::Neon => unsafe { mix_add_neon(dst, src, w, n) },
        Backend::Scalar => mix_add_scalar(dst, src, w, n),
    }
}

/// dst[i] += src[i] as f32 * w[i]; wsum[i] += w[i] for min(len).
/// Used by TD-PSOLA overlap-add; `wsum` collects the Hann normalization.
pub fn mix_add_f32_and_wsum(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32]) {
    let n = dst.len().min(wsum.len()).min(src.len()).min(w.len());
    if n == 0 {
        return;
    }
    match backend() {
        Backend::Avx2 => unsafe { mix_wsum_avx2(dst, wsum, src, w, n) },
        Backend::Sse2 => unsafe { mix_wsum_sse2(dst, wsum, src, w, n) },
        Backend::Neon => unsafe { mix_wsum_neon(dst, wsum, src, w, n) },
        Backend::Scalar => mix_wsum_scalar(dst, wsum, src, w, n),
    }
}

#[inline]
fn mix_wsum_scalar(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    for i in 0..n {
        dst[i] += src[i] as f32 * w[i];
        wsum[i] += w[i];
    }
}

#[inline]
fn mix_add_scalar(dst: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    for i in 0..n {
        dst[i] += src[i] as f32 * w[i];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn mix_add_sse2(dst: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::x86_64::*;
    let mut i = 0usize;
    while i + 4 <= n {
        let s16 = _mm_loadl_epi64(src.as_ptr().add(i) as *const __m128i);
        let s32 = _mm_srai_epi32(_mm_unpacklo_epi16(s16, s16), 16);
        let sf = _mm_cvtepi32_ps(s32);
        let wf = _mm_loadu_ps(w.as_ptr().add(i));
        let d = _mm_loadu_ps(dst.as_ptr().add(i));
        _mm_storeu_ps(dst.as_mut_ptr().add(i), _mm_add_ps(d, _mm_mul_ps(sf, wf)));
        i += 4;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mix_add_avx2(dst: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::x86_64::*;
    let mut i = 0usize;
    while i + 8 <= n {
        let s16 = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
        let s32 = _mm256_cvtepi16_epi32(s16);
        let sf = _mm256_cvtepi32_ps(s32);
        let wf = _mm256_loadu_ps(w.as_ptr().add(i));
        let d = _mm256_loadu_ps(dst.as_ptr().add(i));
        _mm256_storeu_ps(
            dst.as_mut_ptr().add(i),
            _mm256_add_ps(d, _mm256_mul_ps(sf, wf)),
        );
        i += 8;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn mix_wsum_sse2(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::x86_64::*;
    let mut i = 0usize;
    while i + 4 <= n {
        let s16 = _mm_loadl_epi64(src.as_ptr().add(i) as *const __m128i);
        let s32 = _mm_srai_epi32(_mm_unpacklo_epi16(s16, s16), 16);
        let sf = _mm_cvtepi32_ps(s32);
        let wf = _mm_loadu_ps(w.as_ptr().add(i));
        let d = _mm_loadu_ps(dst.as_ptr().add(i));
        _mm_storeu_ps(dst.as_mut_ptr().add(i), _mm_add_ps(d, _mm_mul_ps(sf, wf)));
        let ws = _mm_loadu_ps(wsum.as_ptr().add(i));
        _mm_storeu_ps(wsum.as_mut_ptr().add(i), _mm_add_ps(ws, wf));
        i += 4;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        wsum[i] += w[i];
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mix_wsum_avx2(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::x86_64::*;
    let mut i = 0usize;
    while i + 8 <= n {
        let s16 = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
        let s32 = _mm256_cvtepi16_epi32(s16);
        let sf = _mm256_cvtepi32_ps(s32);
        let wf = _mm256_loadu_ps(w.as_ptr().add(i));
        let d = _mm256_loadu_ps(dst.as_ptr().add(i));
        _mm256_storeu_ps(
            dst.as_mut_ptr().add(i),
            _mm256_add_ps(d, _mm256_mul_ps(sf, wf)),
        );
        let ws = _mm256_loadu_ps(wsum.as_ptr().add(i));
        _mm256_storeu_ps(wsum.as_mut_ptr().add(i), _mm256_add_ps(ws, wf));
        i += 8;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        wsum[i] += w[i];
        i += 1;
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn mix_add_sse2(_dst: &mut [f32], _src: &[i16], _w: &[f32], _n: usize) {
    unreachable!()
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn mix_add_avx2(_dst: &mut [f32], _src: &[i16], _w: &[f32], _n: usize) {
    unreachable!()
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn mix_wsum_sse2(_dst: &mut [f32], _wsum: &mut [f32], _src: &[i16], _w: &[f32], _n: usize) {
    unreachable!()
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn mix_wsum_avx2(_dst: &mut [f32], _wsum: &mut [f32], _src: &[i16], _w: &[f32], _n: usize) {
    unreachable!()
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn mix_wsum_neon(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    mix_wsum_scalar(dst, wsum, src, w, n);
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn mix_wsum_neon(dst: &mut [f32], wsum: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::aarch64::*;
    let mut i = 0usize;
    while i + 4 <= n {
        let s16 = vld1_s16(src.as_ptr().add(i));
        let s32 = vmovl_s16(s16);
        let sf = vcvtq_f32_s32(s32);
        let wf = vld1q_f32(w.as_ptr().add(i));
        let d = vld1q_f32(dst.as_ptr().add(i));
        vst1q_f32(dst.as_mut_ptr().add(i), vaddq_f32(d, vmulq_f32(sf, wf)));
        let ws = vld1q_f32(wsum.as_ptr().add(i));
        vst1q_f32(wsum.as_mut_ptr().add(i), vaddq_f32(ws, wf));
        i += 4;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        wsum[i] += w[i];
        i += 1;
    }
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn mix_add_neon(dst: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    mix_add_scalar(dst, src, w, n);
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn mix_add_neon(dst: &mut [f32], src: &[i16], w: &[f32], n: usize) {
    use std::arch::aarch64::*;
    let mut i = 0usize;
    while i + 4 <= n {
        let s16 = vld1_s16(src.as_ptr().add(i));
        let s32 = vmovl_s16(s16);
        let sf = vcvtq_f32_s32(s32);
        let wf = vld1q_f32(w.as_ptr().add(i));
        let d = vld1q_f32(dst.as_ptr().add(i));
        vst1q_f32(dst.as_mut_ptr().add(i), vaddq_f32(d, vmulq_f32(sf, wf)));
        i += 4;
    }
    while i < n {
        dst[i] += src[i] as f32 * w[i];
        i += 1;
    }
}

/// dst[i] = clamp16(round(a[i] * (1 - w[i]) + b[i] * w[i])).
pub fn crossfade_i16(dst: &mut [i16], a: &[i16], b: &[i16], w: &[f32]) {
    let n = dst.len().min(a.len()).min(b.len()).min(w.len());
    for i in 0..n {
        let v = a[i] as f32 * (1.0 - w[i]) + b[i] as f32 * w[i];
        dst[i] = v.round().clamp(-32768.0, 32767.0) as i16;
    }
}

/// Multiply samples by linear gain (clamped).
pub fn apply_gain_i16(buf: &mut [i16], gain: f32) {
    if (gain - 1.0).abs() < 1e-6 {
        return;
    }
    if gain <= 0.0 {
        for s in buf.iter_mut() {
            *s = 0;
        }
        return;
    }
    for s in buf.iter_mut() {
        let v = (*s as f32) * gain;
        *s = v.round().clamp(-32768.0, 32767.0) as i16;
    }
}

/// Convert f32 accumulation buffer to clamped i16 with normalization weights.
pub fn finalize_f32(src: &[f32], weights: &[f32], dst: &mut Vec<i16>) {
    let n = src.len().min(weights.len());
    dst.clear();
    dst.reserve(n);
    for i in 0..n {
        let w = weights[i];
        let v = if w > 1e-6 { src[i] / w } else { 0.0 };
        dst.push(v.round().clamp(-32768.0, 32767.0) as i16);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_matches_scalar() {
        let src: Vec<i16> = (-500..500).map(|i| (i * 37) as i16).collect();
        let w: Vec<f32> = (0..1000).map(|i| (i as f32) / 1000.0).collect();
        let mut a = vec![1.0f32; 1000];
        let mut b = vec![1.0f32; 1000];
        mix_add_scalar(&mut a, &src, &w, 1000);
        mix_add_f32(&mut b, &src, &w);
        for i in 0..1000 {
            assert!((a[i] - b[i]).abs() < 1e-2, "i={i} {} {}", a[i], b[i]);
        }
    }

    #[test]
    fn mix_wsum_matches_scalar() {
        let src: Vec<i16> = (-777..777).map(|i| (i * 29) as i16).collect();
        let w: Vec<f32> = (0..1554).map(|i| (i as f32 * 0.001).sin().abs()).collect();
        let mut da = vec![0.5f32; 1554];
        let mut db = vec![0.5f32; 1554];
        let mut wa = vec![0.25f32; 1554];
        let mut wb = vec![0.25f32; 1554];
        mix_wsum_scalar(&mut da, &mut wa, &src, &w, 1554);
        mix_add_f32_and_wsum(&mut db, &mut wb, &src, &w);
        for i in 0..1554 {
            assert!((da[i] - db[i]).abs() < 1e-2, "dst i={i}");
            assert!((wa[i] - wb[i]).abs() < 1e-5, "wsum i={i}");
        }
    }
}
