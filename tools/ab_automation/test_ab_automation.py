#!/usr/bin/env python3
"""Synthetic tests for the A/B automation tools.  Stdlib unittest only.

Run:  python3 -m unittest test_ab_automation -v   (from this directory)
All data is generated here; no game captures, logs or personal data.
"""
import io
import json
import os
import struct
import sys
import tempfile
import unittest
import zlib
from contextlib import redirect_stderr, redirect_stdout

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ab_common as ab  # noqa: E402
import capture_manifest  # noqa: E402
import screenshot_diff as sd  # noqa: E402
import summarise  # noqa: E402


def block(label, values, name="synthetic.csv", **cov):
    b = ab.Block(label, name, list(values))
    b.covariates.update(cov)
    return b


def abba(a_vals, b_vals, sessions=2, **cov):
    blocks = []
    for _ in range(sessions):
        blocks += [block("A", a_vals, **cov), block("B", b_vals, **cov),
                   block("B", b_vals, **cov), block("A", a_vals, **cov)]
    return blocks


class StatsTest(unittest.TestCase):
    def test_nearest_rank_and_lows_exact(self):
        s = ab.summarise_intervals([float(i) for i in range(1, 1001)])
        self.assertEqual((s.n, s.p50, s.p95, s.p99), (1000, 500, 950, 990))
        self.assertEqual(s.p999, 999)
        self.assertEqual((s.k_p99, s.k_p999), (10, 1))
        # slowest 1% = 991..1000, mean 995.5 -> inverted mean fps
        self.assertAlmostEqual(s.low_1pct_fps, 1000 / 995.5)
        self.assertAlmostEqual(s.fps_at_p99, 1000 / 990)
        self.assertNotAlmostEqual(s.low_1pct_fps, s.fps_at_p99)
        self.assertAlmostEqual(s.mean_fps, 1000 / 500.5)  # n/sum, not mean fps
        self.assertEqual(s.longest, 1000)
        self.assertEqual(s.delta_median, 1)

    def test_sample_count_rules(self):
        self.assertEqual(ab.grade(2999, 8, ab.CLAIM_N_P99, 8), "SCREENING")
        self.assertEqual(ab.grade(3000, 8, ab.CLAIM_N_P99, 8), "CLAIM")
        self.assertEqual(ab.grade(3000, 4, ab.CLAIM_N_P99, 8),
                         "SCREENING(blocks)")
        self.assertEqual(ab.grade(29999, 16, ab.CLAIM_N_P999, 16),
                         "SCREENING")
        self.assertEqual(ab.grade(30000, 16, ab.CLAIM_N_P999, 16), "CLAIM")

    def test_parse_segment_filter_and_covariates(self):
        text = ("segment,title_frame_ms,audio_dry,draws\n"
                "menu,33.3,0,100\ngameplay,50,1,6000\n"
                "gameplay,60,2,6200\nload,900,0,10\n")
        b = ab.parse_block_text(text, "A", "x.csv")
        self.assertEqual(b.intervals, [50.0, 60.0])
        self.assertEqual(b.excluded, 2)
        self.assertEqual(b.covariates["audio_dry"], 3)
        self.assertEqual(b.covariates["draws"], 6100)

    def test_window_percentiles_refused(self):
        with self.assertRaises(ValueError):
            ab.parse_block_text("window,p50,p99\n1,60,117\n", "A", "w.csv")

    def test_abba_validation(self):
        self.assertEqual(ab.validate_abba(abba([50], [45])), [])
        bad = [block(x, [50]) for x in "ABAB"]
        self.assertTrue(ab.validate_abba(bad))
        self.assertTrue(ab.validate_abba([block("A", [50])]))


class VerdictTest(unittest.TestCase):
    # A: 800 frames/block of 60ms with a 100ms tail; B: 10% faster tail.
    A = [60.0] * 760 + [100.0] * 40
    B = [58.0] * 760 + [90.0] * 40

    def test_good_interval_counts_without_iq_or_manifests_are_screening(self):
        # 8 blocks, n=3200/condition -> claim-grade p99.
        verdict, a, b, _, _ = ab.judge(abba(self.A, self.B),
                                       bootstrap_reps=200)
        self.assertEqual(verdict.status, "SCREENING", verdict.reasons)
        self.assertEqual((a.n, b.n), (3200, 3200))
        self.assertEqual(a.grade_p999(8), "SCREENING")  # 0.1% not claimable

    def test_screening_when_short(self):
        verdict, *_ = ab.judge(abba(self.A[:100], self.B[:100]),
                               bootstrap_reps=50)
        self.assertEqual(verdict.status, "SCREENING")
        self.assertEqual(verdict.exit_code, 2)

    def test_hard_fails_override_fps(self):
        for cov_a, cov_b, needle in (
                ({"audio_dry": 0}, {"audio_dry": 5}, "audio dry"),
                ({"dropped_indirect": 10}, {"dropped_indirect": 11},
                 "dropped indirect"),
                ({"shared_mb": 100}, {"shared_mb": 200}, "shared"),
                ({"draws": 6000}, {"draws": 5000}, "draws differ")):
            blocks = []
            for _ in range(2):
                blocks += [block("A", self.A, **cov_a),
                           block("B", self.B, **cov_b),
                           block("B", self.B, **cov_b),
                           block("A", self.A, **cov_a)]
            verdict, *_ = ab.judge(blocks, bootstrap_reps=50)
            self.assertEqual(verdict.status, "FAIL", needle)
            self.assertTrue(any(needle in f for f in verdict.hard_fails))

    def test_single_block_of_dropped_draws_cannot_disappear_in_median(self):
        blocks = abba(self.A, self.B, dropped_draws=0)
        blocks[1].covariates["dropped_draws"] = 4
        verdict, *_ = ab.judge(blocks, bootstrap_reps=5)
        self.assertEqual(verdict.status, "FAIL")
        self.assertTrue(any("dropped draws increased" in msg for msg in verdict.hard_fails))

    def test_iq_fail_and_p99_regression(self):
        verdict, *_ = ab.judge(abba(self.A, self.B), iq_verdict="FAIL",
                               bootstrap_reps=50)
        self.assertEqual(verdict.status, "FAIL")
        worse = [60.0] * 760 + [110.0] * 40
        verdict, *_ = ab.judge(abba(self.A, worse), bootstrap_reps=50)
        self.assertEqual(verdict.status, "FAIL")

    def test_no_improvement_is_not_pass(self):
        verdict, *_ = ab.judge(abba(self.A, self.A), bootstrap_reps=50)
        self.assertEqual(verdict.status, "FAIL")


class ManifestTest(unittest.TestCase):
    def full(self):
        return {f: "x" for f in ab.REQUIRED_MANIFEST_FIELDS} | {
            "cache": {k: "warm" for k in
                      ("shader", "dstore", "os_file", "in_session")},
            "env": {"LARP_STUTTER": "1"}, "settings": {"texture": -2}}

    def test_missing_fields_named(self):
        m = self.full()
        del m["gpu"], m["cache"]["shader"]
        m["cache"]["dstore"] = "lukewarm"
        missing = ab.validate_manifest(m)
        self.assertIn("gpu", missing)
        self.assertTrue(any(x.startswith("cache.shader") for x in missing))
        self.assertTrue(any(x.startswith("cache.dstore") for x in missing))
        self.assertEqual(ab.validate_manifest(self.full()), [])

    def test_anonymise_paths_and_user(self):
        got = ab.anonymise(
            {"p": r"C:\Users\someone\game\larp.exe", "u": "someone",
             "h": "/home/someone/x"}, username="someone")
        self.assertNotIn("someone", json.dumps(got))

    def test_cli_create_validate_refuse(self):
        with tempfile.TemporaryDirectory() as td:
            out = os.path.join(td, "manifest.json")
            argv = ["create", "--out", out, "--tier", "tierA",
                    "--condition", "A", "--route-id", "street-heavy",
                    "--build-version", "1.0.11", "--build-hash", "639af72",
                    "--binary-sha256", "ab" * 32, "--gpu", "RX 5600 XT 6GB",
                    "--driver", "synthetic", "--cpu", "4C/8T",
                    "--ram", "16GB", "--display", "1920x1080@60",
                    "--settings", '{"texture": -2}', "--upscaler", "FSR",
                    "--frame-generation", "off", "--fps-cap", "30",
                    "--segments", "warmup,gameplay",
                    "--cache", "shader=warm,dstore=warm,os_file=warm,"
                               "in_session=warm",
                    "--capture", "LARP_STUTTER"]
            evidence = [os.path.join(td, n) for n in ("intervals.csv", "iq.json")]
            for name in evidence:
                with open(name, "w") as file:
                    file.write(os.path.basename(name))
            argv.extend(["--intervals", evidence[0], "--iq-report", evidence[1]])
            with redirect_stdout(io.StringIO()):
                self.assertEqual(capture_manifest.main(argv), 0)
                self.assertEqual(capture_manifest.main(["validate", out]), 0)
            with open(out) as fh:
                manifest = json.load(fh)
            self.assertEqual(manifest["binary_sha256"], "ab" * 32)
            self.assertEqual(manifest["intervals_sha256"], ab.sha256_file(evidence[0]))
            self.assertEqual(manifest["iq_report_sha256"], [ab.sha256_file(evidence[1])])
            err = io.StringIO()
            with redirect_stderr(err), redirect_stdout(io.StringIO()):
                self.assertEqual(capture_manifest.main(
                    ["create", "--tier", "tierA"]), 3)
            self.assertIn("gpu", err.getvalue())


def make_png(width, height, channels, pixels, filter_type=0, bit_depth=8,
             colour=None, palette=None):
    """Minimal PNG encoder for synthetic fixtures (all filter types)."""
    colour = {1: 0, 3: 2, 4: 6}[channels] if colour is None else colour
    bpp = max(1, channels * bit_depth // 8)
    row = width * channels * bit_depth // 8
    raw = bytearray()
    prev = bytes(row)
    for y in range(height):
        line = bytearray(pixels[y * row:(y + 1) * row])
        enc = bytearray(row)
        for i in range(row):
            left = line[i - bpp] if i >= bpp else 0
            up, up_left = prev[i], (prev[i - bpp] if i >= bpp else 0)
            pred = {0: 0, 1: left, 2: up, 3: (left + up) >> 1,
                    4: sd._paeth(left, up, up_left)}[filter_type]
            enc[i] = (line[i] - pred) & 0xFF
        raw.append(filter_type)
        raw += enc
        prev = bytes(line)

    def chunk(ctype, payload):
        return (struct.pack(">I", len(payload)) + ctype + payload
                + struct.pack(">I", zlib.crc32(ctype + payload) & 0xFFFFFFFF))
    png = b"\x89PNG\r\n\x1a\n" + chunk(
        b"IHDR", struct.pack(">IIBBBBB", width, height, bit_depth, colour,
                             0, 0, 0))
    if palette:
        png += chunk(b"PLTE", palette)
    return png + chunk(b"IDAT", zlib.compress(bytes(raw))) + chunk(b"IEND", b"")


class ScreenshotTest(unittest.TestCase):
    def img(self, pixels, w=4, h=4, ch=3):
        return sd.Image(w, h, ch, bytes(pixels))

    def test_png_roundtrip_all_filters(self):
        px = bytes((i * 37) % 256 for i in range(8 * 5 * 3))
        for f in range(5):
            img = sd.decode_png(make_png(8, 5, 3, px, filter_type=f))
            self.assertEqual(img.pixels, px, f"filter {f}")
            self.assertEqual((img.width, img.height, img.channels), (8, 5, 3))

    def test_png_rgba_grey_palette_16bit(self):
        rgba = bytes(range(2 * 2 * 4))
        self.assertEqual(sd.decode_png(make_png(2, 2, 4, rgba)).pixels, rgba)
        grey = bytes([0, 90, 180, 255])
        self.assertEqual(sd.decode_png(make_png(2, 2, 1, grey)).pixels, grey)
        pal = sd.decode_png(make_png(2, 1, 1, bytes([0, 1]), colour=3,
                                     palette=bytes([255, 0, 0, 0, 0, 255])))
        self.assertEqual(pal.pixels, bytes([255, 0, 0, 0, 0, 255]))
        px16 = b"".join(struct.pack(">H", v) for v in (0, 0x8000, 0xFFFF, 0x1234))
        img = sd.decode_png(make_png(2, 2, 1, px16, bit_depth=16))
        self.assertEqual(img.pixels, bytes([0, 0x80, 0xFF, 0x12]))

    def test_diff_metrics_and_gate(self):
        a = self.img([100] * 48)
        same = sd.diff_images(a, self.img([100] * 48))
        self.assertTrue(same["exact_pixel_match"])
        self.assertEqual(sd.judge_iq(same, expect_exact=True)[0], "PASS")
        # One pixel of 16 shifted by 20: 6.25% >8/255 -> hard fail vs zero,
        # pass if the A/A floor already contains that much noise.
        px = [100] * 48
        px[0] = 120
        diff = sd.diff_images(a, self.img(px))
        self.assertAlmostEqual(diff["pct_pixels_over_8"], 6.25)
        self.assertEqual(diff["max_channel_diff"], 20)
        self.assertEqual(sd.judge_iq(diff)[0], "FAIL")
        self.assertEqual(sd.judge_iq(diff, floor=diff)[0], "PASS")
        self.assertEqual(sd.judge_iq(diff, floor=same,
                                     expect_exact=True)[0], "FAIL")
        # Exposure: uniform +5% luminance fails even under pixel threshold.
        bright = sd.diff_images(a, self.img([105] * 48))
        self.assertEqual(sd.judge_iq(bright)[0], "FAIL")
        # Dimension change is an IQ hard fail, never a resize-and-compare.
        small = sd.diff_images(a, self.img([100] * 12, w=2, h=2))
        self.assertEqual(sd.judge_iq(small)[0], "FAIL")

    def test_ppm_and_cli(self):
        with tempfile.TemporaryDirectory() as td:
            paths = []
            for name, val in (("a.ppm", 100), ("b.ppm", 100)):
                path = os.path.join(td, name)
                with open(path, "wb") as fh:
                    fh.write(b"P6\n2 2\n255\n" + bytes([val] * 12))
                paths.append(path)
            out = io.StringIO()
            with redirect_stdout(out):
                self.assertEqual(sd.main(paths + ["--expect-exact"]), 0)
            self.assertIn("IQ VERDICT: PASS", out.getvalue())


class SummariseCliTest(unittest.TestCase):
    def write_csv(self, td, name, values):
        path = os.path.join(td, name)
        with open(path, "w") as fh:
            fh.write("segment,title_frame_ms\n")
            fh.writelines(f"gameplay,{v}\n" for v in values)
        return path

    def test_cli_screening_and_shown(self):
        with tempfile.TemporaryDirectory() as td:
            a = self.write_csv(td, "a.csv", [60.0] * 100)
            b = self.write_csv(td, "b.csv", [55.0] * 100)
            argv = ["--block", f"A={a}", "--block", f"B={b}",
                    "--block", f"B={b}", "--block", f"A={a}",
                    "--bootstrap-reps", "50"]
            out = io.StringIO()
            with redirect_stdout(out):
                self.assertEqual(summarise.main(argv), 2)  # SCREENING
                self.assertEqual(
                    summarise.main(argv + ["--screening-ok"]), 2)  # evidence missing
                shown = os.path.join(td, "shown.csv")
                with open(shown, "w") as fh:
                    fh.write("shown_interval_ms\n" + "20.0\n" * 100)
                sargv = ["--block", f"A={shown}", "--block", f"B={shown}",
                         "--block", f"B={shown}", "--block", f"A={shown}",
                         "--stream", "shown"]
                self.assertEqual(summarise.main(sargv), 0)
            self.assertIn("SCREENING", out.getvalue())
            self.assertIn("pacing only", out.getvalue())

    def test_cli_rejects_non_abba(self):
        with tempfile.TemporaryDirectory() as td:
            a = self.write_csv(td, "a.csv", [60.0] * 10)
            err = io.StringIO()
            with redirect_stderr(err):
                self.assertEqual(summarise.main(
                    ["--block", f"A={a}", "--block", f"A={a}"]), 3)
            self.assertIn("ABBA", err.getvalue())


if __name__ == "__main__":
    unittest.main()
