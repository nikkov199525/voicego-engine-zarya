# -*- coding: utf-8 -*-
"""Objective metrics for 22.05k mono S16 WAV pairs.

Reports duration ratio, log-band spectral corr/LSD, DTW cost, energy envelope
corr, F0 contour stats (median F0, voiced fraction, semitone MAE, log-F0
correlation), click score and shimmer. Pure Python (no numpy).
"""
import sys, wave, struct, math

def read_wav(path):
    w = wave.open(path, 'rb')
    n = w.getnframes(); sr = w.getframerate(); ch = w.getnchannels()
    raw = w.readframes(n)
    if ch == 1:
        x = list(struct.unpack('<%dh' % n, raw))
    else:
        v = struct.unpack('<%dh' % (n * ch), raw); x = [v[i * ch] for i in range(n)]
    return x, sr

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

def dtw_cost(a, b, max_dim=None):
    n = len(a); m = len(b)
    if n == 0 or m == 0: return 0.0
    d = len(a[0])
    INF = 1e18
    prev = [INF] * (m + 1); prev[0] = 0.0
    for i in range(1, n + 1):
        cur = [INF] * (m + 1)
        ai = a[i - 1]
        for j in range(1, m + 1):
            bj = b[j - 1]
            dist = sum((ai[k] - bj[k]) ** 2 for k in range(d)) / d
            cur[j] = dist + min(prev[j], cur[j - 1], prev[j - 1])
        prev = cur
    return prev[m] / (n + m)

def env(x, frame=512, hop=256):
    if len(x) < frame: return []
    return [math.log(sum(v * v for v in x[st:st + frame]) / frame + 1.0)
            for st in range(0, len(x) - frame + 1, hop)]

def downsample4(x):
    # simple box average of 4 samples; enough for F0 60..400 Hz at 5512.5 Hz
    n = len(x) // 4
    return [(x[4 * i] + x[4 * i + 1] + x[4 * i + 2] + x[4 * i + 3]) * 0.25 for i in range(n)]

def f0_track(x, sr=22050, fmin=100.0, fmax=400.0):
    # Autocorrelation F0 on 4x decimated signal, 46 ms window, 23 ms hop.
    y = downsample4(x); fs = sr / 4.0
    win = 256; hop = 128
    lag_min = int(fs / fmax); lag_max = int(fs / fmin)
    if len(y) < win: return []
    # window energy normalisation; parabolic interpolation around peak
    out = []
    global_rms = rms(y) + 1e-9
    for st in range(0, len(y) - win + 1, hop):
        seg = y[st:st + win]
        e = sum(v * v for v in seg) / win
        if e < 1e-6 * global_rms * global_rms * 100 + 4.0:
            out.append((st * 4 + win * 2, 0.0, 0.0))
            continue
        # remove mean
        mu = sum(seg) / win
        s = [v - mu for v in seg]
        e0 = sum(v * v for v in s) + 1e-9
        best_lag = 0; best = -1.0
        for lag in range(lag_min, min(lag_max, win - 8)):
            c = 0.0
            for i in range(win - lag):
                c += s[i] * s[i + lag]
            c /= e0
            if c > best:
                best = c; best_lag = lag
        # local peak refinement (parabolic)
        if best_lag and best > 0.30:
            def ac(l):
                c = 0.0
                for i in range(win - l):
                    c += s[i] * s[i + l]
                return c / e0
            ym = ac(best_lag - 1) if best_lag > lag_min else best
            y0 = best
            yp = ac(best_lag + 1) if best_lag + 1 < min(lag_max, win - 8) else best
            den = ym - 2 * y0 + yp
            delta = 0.5 * (ym - yp) / den if abs(den) > 1e-12 else 0.0
            lag = best_lag + max(-0.5, min(0.5, delta))
            out.append((st * 4 + win * 2, fs / lag, min(1.0, max(0.0, best))))
        else:
            out.append((st * 4 + win * 2, 0.0, max(0.0, best)))
    return out

def f0_metrics(fa, fb):
    va = [(t, f) for t, f, c in fa if f > 0]
    vb = [(t, f) for t, f, c in fb if f > 0]
    if not va or not vb:
        return dict(median_a=0.0, median_b=0.0, voiced_a=0.0, voiced_b=0.0,
                    f0_corr=0.0, f0_mae_st=0.0)
    ma = sorted(f for _, f in va)[len(va) // 2]
    mb = sorted(f for _, f in vb)[len(vb) // 2]
    # time-normalised interpolation of log F0 over [0,1] for roughly comparable contour
    def norm(track):
        t0 = track[0][0]; t1 = max(1, track[-1][0])
        return [math.log(f) for _, f in track], [(t - t0) / (t1 - t0) for t, _ in track]
    la, ta = norm(va); lb, tb = norm(vb)
    # sample both at 64 normalised positions with nearest-neighbour/log interp
    def sample(logf, tt):
        res = []
        for k in range(64):
            p = k / 63.0
            # find bracketing
            lo = 0
            while lo + 1 < len(tt) and tt[lo + 1] < p: lo += 1
            hi = min(len(tt) - 1, lo + 1)
            if hi == lo: v = logf[lo]
            else:
                w = (p - tt[lo]) / max(1e-9, tt[hi] - tt[lo])
                w = max(0.0, min(1.0, w)); v = logf[lo] * (1 - w) + logf[hi] * w
            res.append(v)
        return res
    sa = sample(la, ta); sb = sample(lb, tb)
    c = corr(sa, sb)
    mae_st = sum(abs(a - b) for a, b in zip(sa, sb)) / len(sa) * (12.0 / math.log(2.0))
    return dict(median_a=ma, median_b=mb,
                voiced_a=len(va) / max(1, len(fa)), voiced_b=len(vb) / max(1, len(fb)),
                f0_corr=c, f0_mae_st=mae_st)

def click_metrics(x):
    """Discontinuity and rough-voice metrics.

    clicks_per_k counts isolated second-difference outliers (a single-sample
    discontinuity) above 0.8x global RMS per 1000 samples; peakdiff_rms is the
    maximum first-difference divided by RMS; shimmer is the mean absolute
    frame-to-frame log-RMS difference over 20 ms frames.
    """
    if len(x) < 3:
        return dict(clicks_per_k=0.0, jumps=0, peakdiff_rms=0.0, shimmer=0.0)
    r = rms(x) + 1e-9
    clicks = 0
    maxdiff = 0
    for i in range(1, len(x) - 1):
        d = abs(x[i] - x[i - 1])
        if d > maxdiff: maxdiff = d
        sd = abs(2 * x[i] - x[i - 1] - x[i + 1])
        if sd > 0.8 * r:
            clicks += 1
    clicks_per_k = clicks * 1000.0 / len(x)
    hop = 220; win = 440
    rs = []
    for st in range(0, len(x) - win, hop):
        e = rms(x[st:st + win])
        if e > 0.02 * r:
            rs.append(math.log(e + 1.0))
    sh = 0.0
    if len(rs) > 2:
        sh = sum(abs(rs[i] - rs[i - 1]) for i in range(1, len(rs))) / (len(rs) - 1)
    return dict(clicks_per_k=clicks_per_k, jumps=clicks, peakdiff_rms=maxdiff / r, shimmer=sh)

def compare(pa, pb, label=''):
    xa, sra = read_wav(pa); xb, srb = read_wav(pb)
    fa = band_features(xa); fb = band_features(xb)
    na = min(len(fa), len(fb))
    ra = resample_frames(fa, na); rb = resample_frames(fb, na)
    flata = [v for fr in ra for v in fr]; flatb = [v for fr in rb for v in fr]
    lc = corr(flata, flatb)
    lsd = math.sqrt(sum((flata[i] - flatb[i]) ** 2 for i in range(len(flata))) / max(1, len(flata)))
    dtw = dtw_cost(ra, rb)
    ec = corr(env(xa), env(xb))
    f0a = f0_track(xa, sra); f0b = f0_track(xb, srb)
    fm = f0_metrics(f0a, f0b)
    ca = click_metrics(xa); cb = click_metrics(xb)
    dr = len(xa) / max(1, len(xb))
    print(f"{label}: dur {len(xa)}/{len(xb)} ratio {dr:.3f} | logband corr {lc:.3f} LSD {lsd:.2f} DTW {dtw:.2f} | env {ec:.3f} | "
          f"F0 med {fm['median_a']:.0f}/{fm['median_b']:.0f}Hz corr {fm['f0_corr']:.3f} MAE {fm['f0_mae_st']:.1f}st voiced {fm['voiced_a']:.2f}/{fm['voiced_b']:.2f} | "
          f"clicks/k {ca['clicks_per_k']:.1f}/{cb['clicks_per_k']:.1f} peakdiff/rms {ca['peakdiff_rms']:.2f}/{cb['peakdiff_rms']:.2f} shimmer {ca['shimmer']:.2f}/{cb['shimmer']:.2f}")
    return dict(duration_ratio=dr, logband_corr=lc, lsd=lsd, dtw=dtw, env_corr=ec,
                f0=fm, clicks_a=ca, clicks_b=cb)

if __name__ == '__main__':
    if len(sys.argv) < 3:
        print('usage: metrics.py OWN REF [label]'); sys.exit(2)
    compare(sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else 'own vs ref')
