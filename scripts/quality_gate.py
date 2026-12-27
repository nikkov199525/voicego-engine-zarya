#!/usr/bin/env python3
"""Objective quality gate for synthesized WAV pairs (own vs reference).

Usage:
  quality_gate.py --pair OWN.wav:REF.wav [--pair ...] [--report out.json]

Each pair is evaluated with tools/metrics.py; the gate enforces aggregate and
per-pair bounds on duration ratio, log-band spectral correlation, DTW cost,
energy-envelope correlation, F0 accuracy and click/shimmer continuity.
"""
import argparse, json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..', 'tools'))
import metrics


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--pair', action='append', default=[], metavar='OWN:REF')
    ap.add_argument('--own-prefix', default=None)
    ap.add_argument('--ref-dir', default=None)
    ap.add_argument('--report', default=None)
    ap.add_argument('--min-logband-mean', type=float, default=0.78)
    ap.add_argument('--min-logband-each', type=float, default=0.60)
    ap.add_argument('--max-dtw-mean', type=float, default=4.2)
    ap.add_argument('--max-dtw-each', type=float, default=7.0)
    ap.add_argument('--max-dur-dev-mean', type=float, default=0.08)
    ap.add_argument('--max-dur-dev-each', type=float, default=0.18)
    ap.add_argument('--min-env-mean', type=float, default=0.65)
    ap.add_argument('--min-f0-corr-mean', type=float, default=0.35)
    ap.add_argument('--max-f0-mae-mean', type=float, default=2.8)
    ap.add_argument('--max-click-factor', type=float, default=2.2)
    ap.add_argument('--max-click-extra', type=float, default=8.0)
    ap.add_argument('--max-shimmer-diff', type=float, default=0.10)
    args = ap.parse_args()

    pairs = []
    for spec in args.pair:
        if ':' not in spec:
            ap.error(f'bad --pair {spec!r}, expected OWN:REF')
        own, ref = spec.split(':', 1)
        pairs.append((own, ref))
    if args.own_prefix and args.ref_dir:
        own_files = sorted(f for f in os.listdir(args.own_prefix) if f.endswith('.wav'))
        ref_files = sorted(f for f in os.listdir(args.ref_dir) if f.endswith('.wav'))
        if len(own_files) != len(ref_files):
            ap.error(f'pair count mismatch: {len(own_files)} own vs {len(ref_files)} ref')
        for o, r in zip(own_files, ref_files):
            pairs.append((os.path.join(args.own_prefix, o), os.path.join(args.ref_dir, r)))
    if not pairs:
        ap.error('no pairs supplied')

    rows = []
    for own, ref in pairs:
        xa, sra = metrics.read_wav(own)
        xb, srb = metrics.read_wav(ref)
        fa = metrics.band_features(xa); fb = metrics.band_features(xb)
        n = min(len(fa), len(fb))
        ra = metrics.resample_frames(fa, n); rb = metrics.resample_frames(fb, n)
        flata = [v for fr in ra for v in fr]; flatb = [v for fr in rb for v in fr]
        lc = metrics.corr(flata, flatb)
        lsd = (sum((flata[i] - flatb[i]) ** 2 for i in range(len(flata))) / max(1, len(flata))) ** 0.5
        dtw = metrics.dtw_cost(ra, rb)
        ec = metrics.corr(metrics.env(xa), metrics.env(xb))
        f0a = metrics.f0_track(xa, sra); f0b = metrics.f0_track(xb, srb)
        fm = metrics.f0_metrics(f0a, f0b)
        ca = metrics.click_metrics(xa); cb = metrics.click_metrics(xb)
        row = dict(
            own=own, ref=ref,
            dur_ratio=len(xa) / max(1, len(xb)),
            logband_corr=lc, lsd=lsd, dtw=dtw, env_corr=ec,
            f0_corr=fm['f0_corr'], f0_mae_st=fm['f0_mae_st'],
            f0_med_a=fm['median_a'], f0_med_b=fm['median_b'],
            clicks_k_a=ca['clicks_per_k'], clicks_k_b=cb['clicks_per_k'],
            peakdiff_a=ca['peakdiff_rms'], peakdiff_b=cb['peakdiff_rms'],
            shimmer_a=ca['shimmer'], shimmer_b=cb['shimmer'],
            samples_a=len(xa), samples_b=len(xb),
        )
        rows.append(row)
        print(f"{os.path.basename(own)} vs {os.path.basename(ref)}: "
              f"dur {row['dur_ratio']:.3f} logband {lc:.3f} LSD {lsd:.2f} DTW {dtw:.2f} "
              f"env {ec:.3f} F0corr {row['f0_corr']:.3f} F0MAE {row['f0_mae_st']:.2f}st "
              f"clicks/k {row['clicks_k_a']:.1f}/{row['clicks_k_b']:.1f} "
              f"shimmer {row['shimmer_a']:.2f}/{row['shimmer_b']:.2f}")

    n = len(rows)
    mean = lambda key: sum(r[key] for r in rows) / n
    errs = []
    check = lambda cond, msg: None if cond else errs.append(msg)
    # aggregate checks
    dur_devs = [abs(r['dur_ratio'] - 1.0) for r in rows]
    check(sum(dur_devs) / n <= args.max_dur_dev_mean,
          f"mean duration deviation {sum(dur_devs)/n:.3f} > {args.max_dur_dev_mean}")
    for r in rows:
        check(abs(r['dur_ratio'] - 1.0) <= args.max_dur_dev_each,
              f"{os.path.basename(r['own'])} duration ratio {r['dur_ratio']:.3f}")
        check(r['logband_corr'] >= args.min_logband_each,
              f"{os.path.basename(r['own'])} logband {r['logband_corr']:.3f} < {args.min_logband_each}")
        check(r['dtw'] <= args.max_dtw_each,
              f"{os.path.basename(r['own'])} DTW {r['dtw']:.2f} > {args.max_dtw_each}")
        click_limit = r['clicks_k_b'] * args.max_click_factor + args.max_click_extra
        check(r['clicks_k_a'] <= click_limit,
              f"{os.path.basename(r['own'])} clicks/k {r['clicks_k_a']:.1f} > {click_limit:.1f}")
        check(abs(r['shimmer_a'] - r['shimmer_b']) <= args.max_shimmer_diff,
              f"{os.path.basename(r['own'])} shimmer diff {abs(r['shimmer_a']-r['shimmer_b']):.2f}")
    check(mean('logband_corr') >= args.min_logband_mean,
          f"mean logband {mean('logband_corr'):.3f} < {args.min_logband_mean}")
    check(mean('dtw') <= args.max_dtw_mean,
          f"mean DTW {mean('dtw'):.2f} > {args.max_dtw_mean}")
    check(mean('env_corr') >= args.min_env_mean,
          f"mean env corr {mean('env_corr'):.3f} < {args.min_env_mean}")
    check(mean('f0_corr') >= args.min_f0_corr_mean,
          f"mean F0 corr {mean('f0_corr'):.3f} < {args.min_f0_corr_mean}")
    check(mean('f0_mae_st') <= args.max_f0_mae_mean,
          f"mean F0 MAE {mean('f0_mae_st'):.2f}st > {args.max_f0_mae_mean}")

    summary = dict(
        pairs=n,
        duration_abs_dev_mean=sum(dur_devs) / n,
        logband_mean=mean('logband_corr'), logband_min=min(r['logband_corr'] for r in rows),
        dtw_mean=mean('dtw'), dtw_max=max(r['dtw'] for r in rows),
        env_mean=mean('env_corr'),
        f0_corr_mean=mean('f0_corr'), f0_corr_median=sorted(r['f0_corr'] for r in rows)[n // 2],
        f0_mae_mean=mean('f0_mae_st'),
        clicks_mean=mean('clicks_k_a'), clicks_ref_mean=mean('clicks_k_b'),
        shimmer_mean=mean('shimmer_a'), shimmer_ref_mean=mean('shimmer_b'),
    )
    print('SUMMARY', json.dumps(summary, indent=1))
    if args.report:
        with open(args.report, 'w', encoding='utf-8') as f:
            json.dump(dict(summary=summary, pairs=rows, failures=errs), f, indent=1)
    if errs:
        print('GATE FAILED:')
        for e in errs:
            print(' -', e)
        return 1
    print('GATE PASSED')
    return 0


if __name__ == '__main__':
    sys.exit(main())
