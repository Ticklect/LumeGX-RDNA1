"""Synthetic-fixture tests for log_report.py (no real user logs)."""

import io
import json
import tempfile
import unittest
import zipfile
from contextlib import redirect_stdout
from pathlib import Path

from log_report import (anonymise, display_name, frame_stats, main,
                        nearest_rank, parse_frames, parse_log, render,
                        summarise, tail_grade)

# A gameplay window pair plus a menu window, an over-budget card sample,
# FG pacing, descriptor and audio lines, in release-log shape.
LOG = """\
2026-01-01T00:00:00.000000Z  INFO larp::run: starting for C:\\Users\\someone\\Games\\title
2026-01-01T00:00:01.000000Z  INFO larp_gpu::host: host device: selected high-performance adapter adapter=AMD Radeon RX 5600 XT vendor=0x1002 vram_mb=6128
2026-01-01T00:00:01.100000Z  INFO larp_gpu::host: swap chain: presenting to a window width=1920 height=1080 format=28 tearing=false
2026-01-01T00:00:02.000000Z  INFO larp_gpu::cardmem: card memory: streamed textures 2 levels below the title's choice
2026-01-01T00:00:05.000000Z  INFO larp_gpu::host: times between presents over 100 frames: shortest 30.0 ms, median 50.0, 95th percentile 60.0, 99th 70.0, longest 80.0; change from one to the next: median 2.0 ms, 95th percentile 9.0, largest 20.0; 40 over 50 ms
2026-01-01T00:00:05.001000Z  INFO larp_gpu::host: 20.0 fps, 50.0 ms/frame (5.0 ms preparing: copies 0.2 ms 0.4 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 5000 draws/frame; dropped per frame: 5 without a host pipeline (9000 being made), 700 indirect executions; depth twins per frame (LARP_TWIN_KEEP): copies 2.0 made, 2.0 left out
2026-01-01T00:00:05.002000Z  INFO larp_gpu::threadpol: frame threads window: on (record); audio dsp commands 10 in 1 ms (longest 0.5 ms, 0 over 5 ms); xma passes 3, slow(>=4 ms) 0, late(>10 ms gap) 1, dry blocks 4; opus packets 0 in 0 ms (longest 0.0 ms), asked for before ready 0
2026-01-01T00:00:06.000000Z  INFO larp_gpu::hostmem: card memory: the card's own 5600 MB in use of a budget of 5335 MB (2795 MB of it reserved for the process); the PC's shared with the card 700 MB in use; the layer's account on the card 4900 MB, largest: texture objects 1100, alias pool, shared 866, streamed textures 800; committed of 64 KiB or more 100, rounded to 256 KiB steps about 10 MB more (texture objects 10); free in the layer's heaps 40 MB (of it streamed textures' 30)
2026-01-01T00:00:07.000000Z  WARN larp_gpu::cardmem: card memory: full, 5600 MB in use of a budget of 5335 MB for 12 s: the system moves what is past the budget to the PC's memory
2026-01-01T00:00:10.000000Z  INFO larp_gpu::host: times between presents over 300 frames: shortest 5.0 ms, median 16.7, 95th percentile 17.0, 99th 18.0, longest 25.0; change from one to the next: median 0.4 ms, 95th percentile 2.0, largest 8.0; 0 over 50 ms
2026-01-01T00:00:10.001000Z  INFO larp_gpu::host: 60.0 fps, 16.7 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions
2026-01-01T00:00:16.000000Z  INFO larp_gpu::hostmem: card memory: the card's own 5700 MB in use of a budget of 5335 MB (2795 MB of it reserved for the process); the PC's shared with the card 750 MB in use; the layer's account on the card 5000 MB, largest: texture objects 1200, streamed textures 900; committed of 64 KiB or more 110, rounded to 256 KiB steps about 10 MB more (texture objects 10); free in the layer's heaps 30 MB (of it streamed textures' 20)
2026-01-01T00:00:20.000000Z  INFO larp_gpu::dlssfg: MVFG frame generation: on, 2 generated to each frame of the title (3x) generated_each=2
2026-01-01T00:00:25.000000Z  INFO larp_gpu::dlssfg: frame generation: pictures shown 45.0 a second; between them shortest 0.5 ms, median 16.7, 95th percentile 49.0, longest 59.0; 40 of 200 under 8 ms, 70 over 25 ms; 10 of the title's own shown late, 5 generated let go
2026-01-01T00:00:26.000000Z  INFO larp_gpu::descriptor: descriptor tables bound by offset (LARP_TABLE_DIRECT), per frame: 20000 binds (0 entries' list work done), built as before no published list 0; exceptions resolved 5 (1 copies of a list); lists published 9000, again 40 (0.0 read while written); words published 100
2026-01-01T00:00:27.000000Z  INFO larp_gpu::pipeline: pipelines: waits of draws and dispatches in play since the last line waits=3 made_here=2 total_ms=20 longest_ms=9.5 of_4_ms_or_more=2
"""


class TestStats(unittest.TestCase):
    def test_nearest_rank_definition(self):
        values = list(range(1, 101))  # 1..100
        self.assertEqual(nearest_rank(values, 0.50), 50)
        self.assertEqual(nearest_rank(values, 0.95), 95)
        self.assertEqual(nearest_rank(values, 0.99), 99)
        self.assertEqual(nearest_rank(values, 0.999), 100)  # ceil(99.9)=100

    def test_lows_are_inverted_mean_of_slowest_k(self):
        # 990 frames at 50 ms, 10 at 100 ms: 1% low k=10 -> 10 fps exactly,
        # mean fps = 1000 / 50.5, median 50, p99 = 50 (rank 990).
        stats = frame_stats([50.0] * 990 + [100.0] * 10)
        self.assertEqual(stats["n"], 1000)
        self.assertAlmostEqual(stats["mean_fps"], 1000 / 50.5)
        self.assertEqual(stats["median_ms"], 50.0)
        self.assertEqual(stats["p99_ms"], 50.0)
        self.assertEqual(stats["low_1pct"]["k"], 10)
        self.assertAlmostEqual(stats["low_1pct"]["fps"], 10.0)
        self.assertEqual(stats["low_01pct"]["k"], 1)
        self.assertAlmostEqual(stats["low_01pct"]["fps"], 10.0)
        self.assertIn("SCREENING", stats["low_01pct"]["grade"])

    def test_tail_grades(self):
        self.assertIn("SCREENING", tail_grade(9))
        self.assertIn("SCREENING", tail_grade(29))
        self.assertNotIn("SCREENING", tail_grade(30))
        self.assertEqual(tail_grade(100), "strong")

    def test_empty_and_break_frames(self):
        self.assertIsNone(frame_stats([]))
        self.assertEqual(parse_frames("title_frame_ms\n50.0\n9000\n"), [50.0, 9000.0])


class TestParseAndSummarise(unittest.TestCase):
    def setUp(self):
        self.log = parse_log(LOG.splitlines())
        self.report = summarise(self.log)

    def test_context_and_windows(self):
        self.assertEqual(self.report["context"]["adapter"], "AMD Radeon RX 5600 XT")
        self.assertEqual(self.report["context"]["swapchain"], "1920x1080")
        self.assertEqual(self.report["context"]["frame_generation"], "MVFG 3x")
        t = self.report["title_windows"]
        self.assertEqual((t["windows"], t["windows_total"]), (1, 2))  # menu excluded
        self.assertEqual(t["frames_in_present_windows"], 100)
        self.assertEqual(t["over_50ms"], 40)
        self.assertAlmostEqual(t["over_50ms_share"], 0.4)

    def test_no_invented_lows_from_windows(self):
        self.assertIsNone(self.report["title_exact"])
        self.assertTrue(any("NOT computable" in w for w in self.report["warnings"]))
        self.assertIn("not computable", render(self.report, "play.log"))

    def test_dropped_pipeline_vram_shown(self):
        self.assertEqual(self.report["dropped"]["indirect_per_frame_weighted"], 700)
        self.assertEqual(self.report["dropped"]["no_pipeline_per_frame_max"], 5)
        p = self.report["pipeline"]
        self.assertEqual((p["being_made_first"], p["being_made_last"]), (9000, 0))
        self.assertTrue(p["drained"])
        self.assertEqual(p["waits_total"], 3)
        v = self.report["vram"]
        self.assertEqual(v["samples"], 2)
        self.assertEqual(v["over_budget_samples"], 2)
        self.assertEqual(v["over_budget_max_mb"], 5700 - 5335)
        self.assertAlmostEqual(v["approx_seconds_over_budget"], 10.0)
        self.assertEqual(v["shared_mb_peak"], 750)
        self.assertEqual(v["full_events"], 1)
        self.assertEqual(v["largest_pools_last"][0], ("texture objects", 1200))
        self.assertIn(("alias pool, shared", 866), parse_log(LOG.splitlines())["card"][0]["pools"])
        s = self.report["shown"]
        self.assertAlmostEqual(s["under_8ms_share"], 0.20)
        self.assertAlmostEqual(s["over_25ms_share"], 0.35)
        self.assertEqual(self.report["descriptor"]["binds_per_frame_median"], 20000)
        self.assertEqual(self.report["audio_dry_blocks_windows_sum"], 4)

    def test_warnings_flag_quality_and_dropped_work(self):
        joined = " ".join(self.report["warnings"])
        for needle in ("dropped indirect", "over budget", "paging evidence",
                       "quality cut", "sync wait", "low-draw"):
            self.assertIn(needle, joined)

    def test_exact_lows_when_frames_supplied(self):
        report = summarise(self.log, [50.0] * 3000)
        self.assertEqual(report["title_exact"]["low_1pct"]["k"], 30)
        self.assertNotIn("SCREENING", report["title_exact"]["low_1pct"]["grade"])
        self.assertIn("SCREENING", report["title_exact"]["low_01pct"]["grade"])
        self.assertTrue(any("0.1% low rests on k=3" in w for w in report["warnings"]))

    def test_min_draws_zero_includes_menu(self):
        report = summarise(self.log, min_draws=0)
        self.assertEqual(report["title_windows"]["windows"], 2)


class TestAnonymiseAndIo(unittest.TestCase):
    def test_anonymise(self):
        text = (r"C:\Users\someone\Games\x.log /home/someone/y.log "
                r"user=someone host=DESKTOP-ABC data/7952987A/settings.ini "
                r"0x7ff612345678 a@b.example 123e4567-e89b-12d3-a456-426614174000")
        out = anonymise(text)
        for secret in ("someone", "DESKTOP-ABC", "7952987A", "0x7ff612345678",
                       "a@b.example", "123e4567"):
            self.assertNotIn(secret, out)
        self.assertEqual(display_name("lumegx-5bbd56dc-2026-12-22-1797957554798.zip"),
                         "lumegx-<id>-2026-12-22-<ts>.zip")
        self.assertEqual(display_name("/home/someone/play.log"), "play.log")

    def test_zip_and_frames_via_main(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            bundle = folder / "lumegx-abcdef12-2026-01-01-1234567890.zip"
            with zipfile.ZipFile(bundle, "w") as z:
                z.writestr("logs/play.log", LOG)
                z.writestr("data/7952987A/settings.ini", "secret=1")
            frames = folder / "stutter.tsv"
            frames.write_text("s\tms\tmedian_ms\tlate\tdraws\n" +
                              "".join(f"{i}\t50.0\t50.0\t0\t5000\n" for i in range(3000)))
            with redirect_stdout(io.StringIO()) as out:
                self.assertEqual(main([str(bundle), str(frames)]), 0)
            text = out.getvalue()
            self.assertIn("1% low: 20.0 fps", text)
            self.assertNotIn("someone", text)
            self.assertNotIn("abcdef12", text)
            with redirect_stdout(io.StringIO()) as out:
                self.assertEqual(main(["--json", str(bundle)]), 0)
            data = json.loads(out.getvalue())
            self.assertEqual(data["vram"]["over_budget_samples"], 2)
            self.assertNotIn("someone", out.getvalue())

    def test_missing_file_is_error_not_traceback(self):
        self.assertEqual(main(["/nonexistent/play.log"]), 2)


if __name__ == "__main__":
    unittest.main()
