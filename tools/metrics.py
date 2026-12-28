# -*- coding: utf-8 -*-
"""Objective metrics for 22.05k mono S16 WAV pairs.

Reports duration ratio, log-band spectral corr/LSD, DTW cost, energy envelope
corr, F0 contour stats (median F0, voiced fraction, semitone MAE, log-F0
correlation), click score and shimmer. Pure Python (no numpy).
"""
import sys, wave, struct, math, bisect

def read_wav(path):
    with wave.open(path, 'rb') as w:
        n = w.getnframes()
        sr = w.getframerate()
        if w.getnchannels() != 1 or w.getsampwidth() != 2 or sr != 22050:
            raise ValueError(f"{path}: expected mono S16 PCM at 22050 Hz")
        raw = w.readframes(n)
        if len(raw) != 2 * n:
            raise ValueError(f"{path}: truncated PCM")
    return list(struct.unpack('<%dh' % n, raw)), sr

def rms(x):
    if not x: return 0.0
    return math.sqrt(sum(v * v for v in x) / len(x))

def fft(a):
    n = len(a)
    if n <= 1: return a
    j = 0
    for i in range(1, n):
        bit = n >> 1
        while j & bit:
            j ^= bit; bit >>= 1
        j ^= bit
        if i < j: a[i], a[j] = a[j], a[i]
    length = 2
    while length <= n:
        ang = -2 * math.pi / length
        wl = complex(math.cos(ang), math.sin(ang))
        half = length >> 1
        for i in range(0, n, length):
            w = 1 + 0j
            for k in range(half):
                u = a[i + k]; v = a[i + k + half] * w
                a[i + k] = u + v; a[i + k + half] = u - v
                w *= wl
        length <<= 1
    return a

def band_features(x, sr=22050, frame=512, hop=256, nb=24):
    n = len(x)
    if n < frame: x = x + [0] * (frame - n); n = frame
    win = [0.5 - 0.5 * math.cos(2 * math.pi * i / (frame - 1)) for i in range(frame)]
    edges = [80.0 * ((8000.0 / 80.0) ** (b / nb)) for b in range(nb + 1)]
    kb = [(max(1, int(edges[b] * frame / sr)),
           min(frame // 2, max(max(1, int(edges[b] * frame / sr)) + 1,
                               int(edges[b + 1] * frame / sr)))) for b in range(nb)]
    frames = []
    for st in range(0, max(1, n - frame + 1), hop):
        seg = x[st:st + frame]
        if len(seg) < frame: seg = seg + [0] * (frame - len(seg))
        a = [complex(seg[i] * win[i], 0) for i in range(frame)]
        fft(a)
        mag = [abs(a[k]) for k in range(frame // 2)]
        frames.append([math.log(sum(m * m for m in mag[k0:k1]) / max(1, k1 - k0) + 1e-3)
                       for k0, k1 in kb])
    return frames

def corr(a, b):
    n = min(len(a), len(b))
    if n < 2: return 0.0
    a = a[:n]; b = b[:n]
    ma = sum(a) / n; mb = sum(b) / n
    va = sum((v - ma) ** 2 for v in a); vb = sum((v - mb) ** 2 for v in b)
    if va <= 0 or vb <= 0: return 0.0
    return sum((a[i] - ma) * (b[i] - mb) for i in range(n)) / math.sqrt(va * vb)

def resample_frames(fr, target):
    if not fr: return []
    if len(fr) == target: return fr
    out = []
    for i in range(target):
        pos = i * (len(fr) - 1) / max(1, target - 1)
        a = int(pos); b = min(len(fr) - 1, a + 1); w = pos - a
        out.append([fr[a][j] * (1 - w) + fr[b][j] * w for j in range(len(fr[0]))])
    return out

def dtw_alignment(a, b, max_dim=800):
    """Return normalized DTW cost and the monotone path in original frame indices."""
    original_n, original_m = len(a), len(b)
    if not original_n or not original_m:
        return None, []
    if max_dim and max(original_n, original_m) > max_dim:
        scale = max_dim / max(original_n, original_m)
        a = resample_frames(a, max(1, round(original_n * scale)))
        b = resample_frames(b, max(1, round(original_m * scale)))
    n = len(a); m = len(b)
    d = len(a[0])
    INF = 1e18
    prev = [INF] * (m + 1); prev[0] = 0.0
    back = [bytearray(m) for _ in range(n)]
    for i in range(1, n + 1):
        cur = [INF] * (m + 1)
        ai = a[i - 1]
        for j in range(1, m + 1):
            bj = b[j - 1]
            dist = sum((ai[k] - bj[k]) ** 2 for k in range(d)) / d
            # Prefer a diagonal step on equal costs.
            if prev[j - 1] <= prev[j] and prev[j - 1] <= cur[j - 1]:
                base, step = prev[j - 1], 0
            elif prev[j] <= cur[j - 1]:
                base, step = prev[j], 1
            else:
                base, step = cur[j - 1], 2
            cur[j] = dist + base
            back[i - 1][j - 1] = step
        prev = cur
    path = []
    i, j = n - 1, m - 1
    while i >= 0 and j >= 0:
        path.append((round(i * (original_n - 1) / max(1, n - 1)),
                     round(j * (original_m - 1) / max(1, m - 1))))
        step = back[i][j]
        if step != 2:
            i -= 1
        if step != 1:
            j -= 1
    path.reverse()
    return prev[m] / (n + m), path

def dtw_cost(a, b, max_dim=None):
    return dtw_alignment(a, b, max_dim)[0]

def env(x, frame=512, hop=256):
    if len(x) < frame: return []
    return [math.log(sum(v * v for v in x[st:st + frame]) / frame + 1.0)
            for st in range(0, len(x) - frame + 1, hop)]

def downsample4(x):
    # simple box average of 4 samples; enough for F0 60..400 Hz at 5512.5 Hz
    n = len(x) // 4
    return [(x[4 * i] + x[4 * i + 1] + x[4 * i + 2] + x[4 * i + 3]) * 0.25 for i in range(n)]

def f0_track(x, sr=22050, fmin=70.0, fmax=500.0):
    # Autocorrelation F0 on 4x decimated signal, 46 ms window, 23 ms hop.
    y = downsample4(x); fs = sr / 4.0
    win = 256; hop = 128
    lag_min = max(3, int(fs / fmax)); lag_max = min(win - 8, math.ceil(fs / fmin))
    if len(y) < win: return []
    # window energy normalisation; parabolic interpolation around peak
    out = []
    global_rms = rms(y) + 1e-9
    for st in range(0, len(y) - win + 1, hop):
        seg = y[st:st + win]
        e = sum(v * v for v in seg) / win
        if e < (0.025 * global_rms) ** 2 + 4.0:
            out.append((st * 4 + win * 2, 0.0, 0.0))
            continue
        # remove mean
        mu = sum(seg) / win
        s = [v - mu for v in seg]
        energy = [0.0]
        for v in s:
            energy.append(energy[-1] + v * v)
        ac = {}
        for lag in range(lag_min, lag_max + 1):
            c = sum(a * b for a, b in zip(s, s[lag:]))
            ac[lag] = c / math.sqrt(energy[win - lag] * (energy[-1] - energy[lag]) + 1e-9)
        peaks = [lag for lag in range(lag_min + 1, lag_max)
                 if ac[lag] >= ac[lag - 1] and ac[lag] > ac[lag + 1]]
        best = max((ac[lag] for lag in peaks), default=0.0)
        best_lag = next((lag for lag in peaks if ac[lag] >= max(0.55, best * 0.90)), 0)
        # local peak refinement (parabolic)
        if best_lag:
            ym, y0, yp = (ac[best_lag - 1], ac[best_lag], ac[best_lag + 1])
            den = ym - 2 * y0 + yp
            delta = 0.5 * (ym - yp) / den if abs(den) > 1e-12 else 0.0
            lag = best_lag + max(-0.5, min(0.5, delta))
            out.append((st * 4 + win * 2, fs / lag, min(1.0, max(0.0, y0))))
        else:
            out.append((st * 4 + win * 2, 0.0, max(0.0, best)))
    return out

def f0_metrics(fa, fb, aligned_indices=None):
    va = [(t, f) for t, f, c in fa if f > 0]
    vb = [(t, f) for t, f, c in fb if f > 0]
    ma = sorted(f for _, f in va)[len(va) // 2] if va else 0.0
    mb = sorted(f for _, f in vb)[len(vb) // 2] if vb else 0.0
    # Align on the whole utterance timeline, excluding unvoiced frame pairs.
    # A missing/unvoiced pitch track cannot have a zero pitch error.
    n = min(len(fa), len(fb))
    if aligned_indices is None:
        aligned_indices = [
            (round(i * (len(fa) - 1) / max(1, n - 1)),
             round(i * (len(fb) - 1) / max(1, n - 1)))
            for i in range(n)
        ]
    paired = []
    for i, j in aligned_indices:
        a = fa[i][1]
        b = fb[j][1]
        if a > 0 and b > 0:
            paired.append((math.log(a), math.log(b)))
    c = corr(*zip(*paired)) if len(paired) >= 2 else None
    mae_st = (sum(abs(a - b) for a, b in paired) / len(paired)
              * (12.0 / math.log(2.0))) if paired else None
    return dict(median_a=ma, median_b=mb,
                voiced_a=len(va) / max(1, len(fa)), voiced_b=len(vb) / max(1, len(fb)),
                f0_corr=c, f0_mae_st=mae_st, paired_voiced_frames=len(paired))

def click_metrics(x):
    """Discontinuity and rough-voice metrics.

    clicks_per_k counts large isolated first-difference outliers relative to
    the surrounding samples. roughness_per_k counts large second differences.
    These are waveform discontinuity proxies; peakdiff_rms is the
    maximum first-difference divided by RMS; shimmer is the mean absolute
    frame-to-frame log-RMS difference over 20 ms frames.
    """
    if len(x) < 3:
        return dict(clicks_per_k=0.0, roughness_per_k=0.0, jumps=0, peakdiff_rms=0.0, shimmer=0.0)
    r = rms(x) + 1e-9
    clicks = 0
    diffs = [abs(b - a) for a, b in zip(x, x[1:])]
    maxdiff = max(diffs)
    rough = sum(abs(2 * x[i] - x[i - 1] - x[i + 1]) > 0.8 * r
                for i in range(1, len(x) - 1))
    for i in range(4, len(diffs) - 4):
        d = diffs[i]
        neighbours = diffs[i - 4:i] + diffs[i + 1:i + 5]
        if d > 0.8 * r and d > 4 * (sum(neighbours) / len(neighbours) + 1):
            clicks += 1
    clicks_per_k = clicks * 1000.0 / len(x)
    hop = 220; win = 440
    rs = []
    for st in range(0, len(x) - win + 1, hop):
        e = rms(x[st:st + win])
        if e > 0.02 * r:
            rs.append(math.log(e + 1.0))
    sh = 0.0
    if len(rs) > 2:
        sh = sum(abs(rs[i] - rs[i - 1]) for i in range(1, len(rs))) / (len(rs) - 1)
    return dict(clicks_per_k=clicks_per_k, roughness_per_k=rough * 1000.0 / len(x),
                jumps=clicks, peakdiff_rms=maxdiff / r, shimmer=sh)

def evaluate(xa, xb, sr=22050):
    fa = band_features(xa); fb = band_features(xb)
    na = min(len(fa), len(fb))
    ra = resample_frames(fa, na); rb = resample_frames(fb, na)
    flata = [v for fr in ra for v in fr]; flatb = [v for fr in rb for v in fr]
    timeline_corr = corr(flata, flatb)
    dtw, path = dtw_alignment(fa, fb)
    rms_a, rms_b = rms(xa), rms(xb)
    level_delta_db = None
    level_matched_dtw = None
    if rms_a > 0 and rms_b > 0:
        level_delta_db = 20.0 * math.log10(rms_a / rms_b)
        # Match overall energy without modifying either waveform or
        # clipping the louder one. The original DTW still measures level.
        scale = (rms_b / rms_a) ** 2
        matched_features = [[math.log(max(0.0, math.exp(v) - 1e-3) * scale + 1e-3)
                             for v in frame] for frame in fa]
        level_matched_dtw, _ = dtw_alignment(matched_features, fb)
    aligned_a = [v for i, _ in path for v in fa[i]]
    aligned_b = [v for _, j in path for v in fb[j]]
    lc = corr(aligned_a, aligned_b)
    lsd = math.sqrt(sum((a - b) ** 2 for a, b in zip(aligned_a, aligned_b)) / max(1, len(aligned_a)))
    ea = [[v] for v in env(xa)]; eb = [[v] for v in env(xb)]
    ne = min(len(ea), len(eb))
    ec = corr([v[0] for v in resample_frames(ea, ne)],
              [v[0] for v in resample_frames(eb, ne)])
    f0a = f0_track(xa, sr); f0b = f0_track(xb, sr)
    timeline_f0 = f0_metrics(f0a, f0b)
    def nearest(track_times, sample):
        i = bisect.bisect_left(track_times, sample)
        if i >= len(track_times):
            return len(track_times) - 1
        if i > 0 and sample - track_times[i - 1] < track_times[i] - sample:
            return i - 1
        return i
    pitch_path = []
    if f0a and f0b:
        ta = [t for t, _, _ in f0a]
        tb = [t for t, _, _ in f0b]
        for i, j in path:
            # Spectral and F0 analysis use their own frame sizes and hops.
            sa, sb = i * 256 + 256, j * 256 + 256
            if not (ta[0] - 256 <= sa <= ta[-1] + 256 and tb[0] - 256 <= sb <= tb[-1] + 256):
                continue
            pair = nearest(ta, sa), nearest(tb, sb)
            if not pitch_path or pair != pitch_path[-1]:
                pitch_path.append(pair)
    fm = f0_metrics(f0a, f0b, pitch_path)
    ca = click_metrics(xa); cb = click_metrics(xb)
    dr = len(xa) / len(xb) if xb else None
    return dict(duration_ratio=dr, logband_corr=lc, timeline_logband_corr=timeline_corr,
                lsd=lsd, dtw=dtw, env_corr=ec, f0=fm, timeline_f0=timeline_f0,
                clicks_a=ca, clicks_b=cb, rms_a=rms_a, rms_b=rms_b,
                level_matched_dtw=level_matched_dtw, level_delta_db=level_delta_db,
                peak_a=max((abs(x) for x in xa), default=0),
                peak_b=max((abs(x) for x in xb), default=0),
                full_scale_a=sum(abs(x) >= 32767 for x in xa),
                full_scale_b=sum(abs(x) >= 32767 for x in xb),
                samples_a=len(xa), samples_b=len(xb))

def compare(pa, pb, label=''):
    xa, sr = read_wav(pa); xb, _ = read_wav(pb)
    m = evaluate(xa, xb, sr)
    fm, ca, cb = m['f0'], m['clicks_a'], m['clicks_b']
    fmt = lambda value, digits: f"{value:.{digits}f}" if value is not None else "n/a"
    dr, lc, lsd, dtw, ec = (m[k] for k in ('duration_ratio', 'logband_corr', 'lsd', 'dtw', 'env_corr'))
    print(f"{label}: dur {len(xa)}/{len(xb)} ratio {fmt(dr, 3)} | logband aligned {lc:.3f} timeline {m['timeline_logband_corr']:.3f} LSD {lsd:.2f} DTW {dtw:.2f} | env {ec:.3f} | "
          f"F0 med {fm['median_a']:.0f}/{fm['median_b']:.0f}Hz corr {fmt(fm['f0_corr'], 3)} MAE {fmt(fm['f0_mae_st'], 1)}st voiced {fm['voiced_a']:.2f}/{fm['voiced_b']:.2f} | "
          f"clicks/k {ca['clicks_per_k']:.1f}/{cb['clicks_per_k']:.1f} peakdiff/rms {ca['peakdiff_rms']:.2f}/{cb['peakdiff_rms']:.2f} shimmer {ca['shimmer']:.2f}/{cb['shimmer']:.2f}")
    return m

if __name__ == '__main__':
    if len(sys.argv) < 3:
        print('usage: metrics.py OWN REF [label]'); sys.exit(2)
    compare(sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else 'own vs ref')
