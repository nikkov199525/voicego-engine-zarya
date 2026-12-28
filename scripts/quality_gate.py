#!/usr/bin/env python3
"""Objective quality gate for synthesized WAV pairs (own vs reference).

Usage:
  quality_gate.py --pair OWN.wav:REF.wav [--pair ...] [--report out.json]

Each pair is evaluated with tools/metrics.py; the gate enforces aggregate and
per-pair bounds on duration ratio, log-band spectral correlation, DTW cost,
energy-envelope correlation, F0 accuracy and click/shimmer continuity.
"""
import argparse, json, os, sys, statistics, wave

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
    ap.add_argument('--max-own-peak', type=int, default=24000,
                    help='maximum absolute S16 sample level in synthesized output')
    args = ap.parse_args()

    pairs = []
    for spec in args.pair:
        # A Windows drive prefix is part of the filename, not the pair separator.
        start = 2 if len(spec) > 2 and spec[1] == ':' and spec[0].isalpha() else 0
        sep = spec.find(':', start)
        if sep < 0:
            ap.error(f'bad --pair {spec!r}, expected OWN:REF')
        own, ref = spec[:sep], spec[sep+1:]
        if not own or not ref:
            ap.error(f'bad --pair {spec!r}, expected OWN:REF')
        pairs.append((own, ref))
    if bool(args.own_prefix) != bool(args.ref_dir):
        ap.error('--own-prefix and --ref-dir must be supplied together')
    if args.own_prefix and args.ref_dir:
        own_files = sorted(f for f in os.listdir(args.own_prefix) if f.endswith('.wav'))
        ref_files = sorted(f for f in os.listdir(args.ref_dir) if f.endswith('.wav'))
        if own_files != ref_files:
            ap.error(f'WAV filename mismatch: own-only {sorted(set(own_files)-set(ref_files))}; '
                     f'ref-only {sorted(set(ref_files)-set(own_files))}')
        for name in own_files:
            pairs.append((os.path.join(args.own_prefix, name), os.path.join(args.ref_dir, name)))
    if not pairs:
        ap.error('no pairs supplied')

    rows = []
    for own, ref in pairs:
        try:
            m = metrics.compare(own, ref, os.path.basename(own))
        except (ValueError, OSError, wave.Error) as exc:
            ap.error(str(exc))
        fm, ca, cb = m['f0'], m['clicks_a'], m['clicks_b']
        if m['duration_ratio'] is None or m['rms_b'] == 0:
            ap.error(f'{ref}: empty or silent reference')
        row = dict(
            own=own, ref=ref,
            dur_ratio=m['duration_ratio'],
            logband_corr=m['logband_corr'], lsd=m['lsd'], dtw=m['dtw'], env_corr=m['env_corr'],
            timeline_logband_corr=m['timeline_logband_corr'],
            timeline_f0_corr=m['timeline_f0']['f0_corr'], timeline_f0_mae_st=m['timeline_f0']['f0_mae_st'],
            f0_corr=fm['f0_corr'], f0_mae_st=fm['f0_mae_st'],
            f0_med_a=fm['median_a'], f0_med_b=fm['median_b'],
            clicks_k_a=ca['clicks_per_k'], clicks_k_b=cb['clicks_per_k'],
            peakdiff_a=ca['peakdiff_rms'], peakdiff_b=cb['peakdiff_rms'],
            shimmer_a=ca['shimmer'], shimmer_b=cb['shimmer'],
            samples_a=m['samples_a'], samples_b=m['samples_b'],
            rms_a=m['rms_a'], rms_b=m['rms_b'],
            level_matched_dtw=m['level_matched_dtw'], level_delta_db=m['level_delta_db'],
            peak_a=m['peak_a'], peak_b=m['peak_b'],
            full_scale_a=m['full_scale_a'], full_scale_b=m['full_scale_b'],
            f0_paired_frames=fm['paired_voiced_frames'],
            voiced_a=fm['voiced_a'], voiced_b=fm['voiced_b'],
            roughness_a=ca['roughness_per_k'], roughness_b=cb['roughness_per_k'],
        )
        rows.append(row)

    n = len(rows)
    def mean(key):
        values = [r[key] for r in rows if r[key] is not None]
        return sum(values) / len(values) if values else None
    errs = []
    check = lambda cond, msg: None if cond else errs.append(msg)
    # aggregate checks
    dur_devs = [abs(r['dur_ratio'] - 1.0) for r in rows]
    check(sum(dur_devs) / n <= args.max_dur_dev_mean,
          f"mean duration deviation {sum(dur_devs)/n:.3f} > {args.max_dur_dev_mean}")
    for r in rows:
        check(r['samples_a'] > 0 and r['rms_a'] > 0,
              f"{os.path.basename(r['own'])} empty or silent output")
        check(r['peak_a'] <= args.max_own_peak and r['full_scale_a'] == 0,
              f"{os.path.basename(r['own'])} peak {r['peak_a']} exceeds headroom")
        check(r['f0_corr'] is not None and r['f0_mae_st'] is not None,
              f"{os.path.basename(r['own'])} insufficient paired voiced frames")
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
    f0_corr, f0_mae = mean('f0_corr'), mean('f0_mae_st')
    check(f0_corr is not None and f0_corr >= args.min_f0_corr_mean,
          f"mean F0 corr {f0_corr} < {args.min_f0_corr_mean}")
    check(f0_mae is not None and f0_mae <= args.max_f0_mae_mean,
          f"mean F0 MAE {f0_mae} > {args.max_f0_mae_mean}st")

    summary = dict(
        pairs=n,
        duration_abs_dev_mean=sum(dur_devs) / n,
        logband_mean=mean('logband_corr'), logband_min=min(r['logband_corr'] for r in rows),
        timeline_logband_mean=mean('timeline_logband_corr'),
        dtw_mean=mean('dtw'), dtw_max=max(r['dtw'] for r in rows),
        level_matched_dtw_mean=mean('level_matched_dtw'),
        level_delta_db_mean=mean('level_delta_db'),
        peak_max=max(r['peak_a'] for r in rows),
        peak_ref_max=max(r['peak_b'] for r in rows),
        full_scale_samples=sum(r['full_scale_a'] for r in rows),
        full_scale_ref_samples=sum(r['full_scale_b'] for r in rows),
        env_mean=mean('env_corr'),
        f0_corr_mean=f0_corr,
        timeline_f0_corr_mean=mean('timeline_f0_corr'),
        timeline_f0_mae_mean=mean('timeline_f0_mae_st'),
        f0_corr_median=statistics.median(r['f0_corr'] for r in rows if r['f0_corr'] is not None)
            if f0_corr is not None else None,
        f0_valid_pairs=sum(r['f0_corr'] is not None for r in rows),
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
