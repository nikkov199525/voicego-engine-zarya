import math
import pathlib
import subprocess
import sys
import tempfile
import unittest
import wave

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import metrics


class MetricsTests(unittest.TestCase):
    def test_gain_matched_comparison_and_peak_level(self):
        x = [int(5000 * math.sin(2 * math.pi * 220 * i / 22050)) for i in range(6000)]
        y = [2 * value for value in x]
        result = metrics.evaluate(x, y)
        self.assertAlmostEqual(result["level_delta_db"], -6.0206, places=3)
        self.assertLess(result["level_matched_dtw"], result["dtw"])
        self.assertEqual(result["peak_a"], max(abs(v) for v in x))
        self.assertEqual(result["full_scale_a"], 0)

    def test_alignment_retains_original_frame_indices(self):
        a = [[0.0], [1.0], [2.0]]
        b = [[0.0], [0.0], [1.0], [2.0], [2.0]]
        cost, path = metrics.dtw_alignment(a, b)
        self.assertEqual(cost, 0.0)
        self.assertEqual(path[0], (0, 0))
        self.assertEqual(path[-1], (2, 4))
        self.assertTrue(all(i <= k and j <= l for (i, j), (k, l) in zip(path, path[1:])))
        _, capped = metrics.dtw_alignment(a, b, max_dim=3)
        self.assertEqual(capped[0], (0, 0))
        self.assertEqual(capped[-1], (2, 4))

    def test_identical_tone_and_missing_voicing(self):
        tone = [int(5000 * math.sin(2 * math.pi * 220 * i / 22050)) for i in range(6000)]
        result = metrics.evaluate(tone, tone)
        self.assertAlmostEqual(result["logband_corr"], 1.0)
        self.assertEqual(result["dtw"], 0.0)
        self.assertAlmostEqual(result["f0"]["median_a"], 220, delta=3)
        self.assertEqual(result["f0"]["f0_mae_st"], 0.0)
        no_pitch = metrics.f0_metrics([], [])
        self.assertIsNone(no_pitch["f0_corr"])
        self.assertIsNone(no_pitch["f0_mae_st"])
        one = metrics.f0_metrics([(0, 220, 1)], [(0, 220, 1)])
        self.assertIsNone(one["f0_corr"])
        self.assertEqual(one["f0_mae_st"], 0)

    def test_click_proxy_distinguishes_isolated_step(self):
        x = [int(4000 * math.sin(i * 0.04)) for i in range(2000)]
        clean = metrics.click_metrics(x)
        disrupted = [v + (10000 if i >= 1000 else 0) for i, v in enumerate(x)]
        self.assertGreater(metrics.click_metrics(disrupted)["jumps"], clean["jumps"])

    def test_rejects_bad_wav_and_mismatched_names(self):
        with tempfile.TemporaryDirectory() as temp:
            own, ref = pathlib.Path(temp) / "own", pathlib.Path(temp) / "ref"
            own.mkdir()
            ref.mkdir()
            path = own / "a.wav"
            with wave.open(str(path), "wb") as writer:
                writer.setparams((2, 2, 22050, 0, "NONE", "not compressed"))
                writer.writeframes(b"\0" * 16)
            with self.assertRaises(ValueError):
                metrics.read_wav(str(path))
            (ref / "b.wav").touch()
            result = subprocess.run([sys.executable, str(ROOT / "scripts/quality_gate.py"),
                                     "--own-prefix", str(own), "--ref-dir", str(ref)],
                                    capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("WAV filename mismatch", result.stderr)


if __name__ == "__main__":
    unittest.main()
