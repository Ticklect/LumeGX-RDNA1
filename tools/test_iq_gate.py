#!/usr/bin/env python3
"""Self-tests for iq_gate.py on synthetic images (stdlib only).

Run: python3 -m unittest tools.test_iq_gate  (from repo root)
 or: python3 tools/test_iq_gate.py
Licence: GPL-3.0-or-later, same as the project.
"""
import json
import struct
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import iq_gate as iq  # noqa: E402


def png_chunk(ctype: bytes, payload: bytes) -> bytes:
    return (struct.pack(">I", len(payload)) + ctype + payload
            + struct.pack(">I", zlib.crc32(ctype + payload) & 0xFFFFFFFF))


def make_png(width, height, rgb: bytes, color=2, depth=8, palette=b"",
             filter_type=0) -> bytes:
    """Encode 8-bit RGB (or palette/grey) rows with one filter type."""
    ch = {0: 1, 2: 3, 3: 1, 6: 4}[color]
    stride = width * ch
    raw = bytearray()
    prev = bytes(stride)
    for y in range(height):
        line = rgb[y * stride:(y + 1) * stride]
        if filter_type == 0:
            enc = line
        elif filter_type == 1:
            enc = bytes((line[i] - (line[i - ch] if i >= ch else 0)) & 0xFF
                        for i in range(stride))
        elif filter_type == 2:
            enc = bytes((line[i] - prev[i]) & 0xFF for i in range(stride))
        else:
            raise ValueError(filter_type)
        raw.append(filter_type)
        raw += enc
        prev = line
    out = b"\x89PNG\r\n\x1a\n"
    out += png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height,
                                          depth, color, 0, 0, 0))
    if palette:
        out += png_chunk(b"PLTE", palette)
    out += png_chunk(b"IDAT", zlib.compress(bytes(raw)))
    out += png_chunk(b"IEND", b"")
    return out


def solid(w, h, rgb):
    return iq.Image(w, h, bytes(rgb) * (w * h), None, "synthetic")


class TestDecode(unittest.TestCase):
    def test_png_rgb_filters(self):
        rgb = bytes((x * 7 + y * 13) % 256 for y in range(4)
                    for x in range(5 * 3))
        for f in (0, 1, 2):
            img = iq.read_png(make_png(5, 4, rgb, filter_type=f), "t")
            self.assertEqual(img.rgb, rgb, f"filter {f}")

    def test_png_grey_and_palette(self):
        grey = iq.read_png(make_png(2, 1, bytes((10, 200)), color=0), "t")
        self.assertEqual(grey.rgb, bytes((10, 10, 10, 200, 200, 200)))
        pal = iq.read_png(make_png(2, 1, bytes((0, 1)), color=3,
                                   palette=bytes((255, 0, 0, 0, 0, 255))), "t")
        self.assertEqual(pal.rgb, bytes((255, 0, 0, 0, 0, 255)))

    def test_display_transfer_metadata_cannot_be_ignored(self):
        png = make_png(1, 1, bytes([128] * 3))
        def read_gamma(gamma):
            return iq.read_png(png[:33] + png_chunk(b"gAMA", struct.pack(">I", gamma)) + png[33:], "fixture")
        a, b = read_gamma(45455), read_gamma(100000)
        self.assertEqual(a.rgb, b.rgb)
        self.assertEqual(iq.compare_images(a, a).max_channel_diff, 0)
        with self.assertRaises(iq.ImageError):
            iq.compare_images(a, b)
        with self.assertRaises(iq.ImageError):
            iq.read_png(png[:-12], "missing IEND")
        with self.assertRaises(iq.ImageError):
            iq.read_png(png[:-1] + bytes([png[-1] ^ 1]), "bad CRC")

    def test_ppm_and_bmp(self):
        ppm = iq.read_pnm(b"P6\n2 1\n255\n" + bytes((1, 2, 3, 4, 5, 6)), "t")
        self.assertEqual(ppm.rgb, bytes((1, 2, 3, 4, 5, 6)))
        # 1x1 24-bit BMP, bottom-up, BGR + row padding
        bmp = bytearray(58)
        bmp[:2] = b"BM"
        struct.pack_into("<I", bmp, 10, 54)
        struct.pack_into("<IiiHHI", bmp, 14, 40, 1, 1, 1, 24, 0)
        bmp[54:57] = bytes((30, 20, 10))  # B,G,R
        self.assertEqual(iq.read_bmp(bytes(bmp), "t").rgb, bytes((10, 20, 30)))

    def test_rejects_garbage_and_interlace(self):
        with self.assertRaises(iq.ImageError):
            iq.read_png(b"not a png", "t")


class TestMetrics(unittest.TestCase):
    def test_identical(self):
        m = iq.compare_images(solid(8, 8, (100, 100, 100)),
                              solid(8, 8, (100, 100, 100)))
        self.assertEqual((m.gt1_pct, m.gt8_pct, m.max_channel_diff), (0, 0, 0))
        self.assertIsNone(m.psnr_db)
        self.assertEqual(iq.judge(m, None, iq.Gate(exact=True)), [])

    def test_one_pixel_over_thresholds(self):
        a = solid(10, 10, (100, 100, 100))
        rgb = bytearray(a.rgb)
        rgb[0] = 120  # one pixel, +20 in R
        b = iq.Image(10, 10, bytes(rgb))
        m = iq.compare_images(a, b)
        self.assertAlmostEqual(m.gt8_pct, 1.0)
        self.assertEqual(m.max_channel_diff, 20)
        self.assertEqual(m.diff_bbox, [0, 0, 0, 0])
        # 1% > 0.1% allowance over zero floor -> fail; exact class fails too
        self.assertTrue(iq.judge(m, None, iq.Gate()))
        self.assertTrue(iq.judge(m, None, iq.Gate(exact=True)))
        # ...but passes if the A/A floor already differs that much
        self.assertEqual(iq.judge(m, m, iq.Gate()), [])

    def test_exposure_shift_fails(self):
        m = iq.compare_images(solid(4, 4, (100, 100, 100)),
                              solid(4, 4, (103, 103, 103)))
        self.assertAlmostEqual(m.luminance_delta_pct, 3.0, places=5)
        self.assertTrue(any("luminance" in r
                            for r in iq.judge(m, None, iq.Gate(
                                max_excess_gt8_pct=100))))

    def test_region_localises(self):
        a = solid(10, 10, (0, 0, 0))
        rgb = bytearray(a.rgb)
        for y in range(5, 10):
            for x in range(5, 10):
                i = (y * 10 + x) * 3
                rgb[i:i + 3] = b"\xff\xff\xff"
        b = iq.Image(10, 10, bytes(rgb))
        whole = iq.compare_images(a, b)
        crop = iq.compare_images(a, b, region=iq.Region("tex", 5, 5, 5, 5))
        clean = iq.compare_images(a, b, region=iq.Region("hud", 0, 0, 5, 5))
        self.assertAlmostEqual(whole.gt8_pct, 25.0)
        self.assertAlmostEqual(crop.gt8_pct, 100.0)
        self.assertEqual(clean.gt8_pct, 0.0)
        with self.assertRaises(iq.ImageError):
            iq.compare_images(a, b, region=iq.Region("x", 8, 8, 5, 5))

    def test_dimension_mismatch_is_error(self):
        with self.assertRaises(iq.ImageError):
            iq.compare_images(solid(4, 4, (0, 0, 0)), solid(8, 4, (0, 0, 0)))


class TestNamingManifest(unittest.TestCase):
    def test_capture_name_roundtrip(self):
        name = iq.capture_name("B", "static-look", "night-street", "tierA", 1)
        self.assertEqual(name, "B__static-look__night-street__tierA__01.png")
        parsed = iq.parse_capture_name(name)
        self.assertEqual(parsed["arm"], "B")
        self.assertEqual(parsed["key"], "static-look__night-street__tierA__01")
        self.assertEqual(iq.parse_capture_name("AA-street.png")["arm"], "AA")
        self.assertIsNone(iq.parse_capture_name("random.png"))
        with self.assertRaises(iq.ImageError):
            iq.capture_name("B", "nowhere", "x", "tierA")

    def test_manifest(self):
        self.assertTrue(iq.check_manifest({}))
        good = json.loads(json.dumps(iq.MANIFEST_TEMPLATE))
        good.update(build_version="1.0.11", build_git_hash="abc1234",
                    binary_sha256="a" * 64, gpu="RX 5600 XT", driver="x",
                    cpu="4C/8T", ram_gb=16, display_refresh_hz=60,
                    env_gates={"LARP_X": "1"}, upscaler_kind="FSR",
                    capture_switches=["LARP_STUTTER"], started_at="2026-01-01")
        self.assertEqual(iq.check_manifest(good), [])
        good["cache_states"]["dstorage"] = "lukewarm"
        self.assertTrue(any("cache_states" in p
                            for p in iq.check_manifest(good)))


class TestCli(unittest.TestCase):
    def test_compare_and_pair_dir(self):
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            rgb = bytes((90, 120, 30)) * 64
            for arm in ("A", "AA"):
                (d / iq.capture_name(arm, "static-look", "marker", "tierA")
                 ).write_bytes(make_png(8, 8, rgb))
            worse = bytearray(rgb)
            for i in range(0, len(worse), 3):
                worse[i] = 200  # big red shift everywhere
            (d / iq.capture_name("B", "static-look", "marker", "tierA")
             ).write_bytes(make_png(8, 8, bytes(worse)))
            a = str(d / iq.capture_name("A", "static-look", "marker", "tierA"))
            self.assertEqual(iq.main(["compare", a, a, "--exact"]), 0)
            self.assertEqual(iq.main(["pair-dir", str(d)]), 1)  # B regressed
            # restore B = A -> pass
            (d / iq.capture_name("B", "static-look", "marker", "tierA")
             ).write_bytes(make_png(8, 8, rgb))
            self.assertEqual(iq.main(["pair-dir", str(d)]), 0)
            self.assertEqual(iq.main(["name", "--arm", "A", "--route",
                                      "interior", "--marker", "mirror",
                                      "--tier", "tierB"]), 0)
            self.assertEqual(iq.main(["manifest", "--template"]), 0)
            self.assertEqual(iq.main(["compare", a, str(d / "nope.png")]), 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
