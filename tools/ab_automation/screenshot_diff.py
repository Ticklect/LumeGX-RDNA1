#!/usr/bin/env python3
"""Screenshot IQ gate diff (checklist section 6).  Standard library only.

  screenshot_diff.py A.png B.png [--aa-a AA1.png --aa-b AA2.png]
                     [--expect-exact] [--json out.json]

Reports exact file/pixel hashes, % pixels differing by >1/255 and >8/255
(any channel), max channel diff, and mean luminance (exposure) delta.
Thresholds are relative to the A/A nondeterminism floor, never assumed
zero: hard fail if B-vs-A exceeds the A/A floor by >0.1% of pixels at
>8/255, or exposure shifts >1%, or dimensions differ.  --expect-exact is
for pure CPU/bookkeeping patches: any diff beyond the A/A floor fails.

PNG decoding is implemented here (zlib + unfiltering): colour types
0/2/3/4/6 at bit depths 1/2/4/8/16, non-interlaced.  Interlaced (Adam7)
PNGs -- rare for screenshots -- need the optional Pillow fallback:
`pip install Pillow`, used only when present and only for files this
decoder cannot read.  PPM/PGM (P2/P3/P5/P6) are also accepted, which is
handy for synthetic tests.  Exit: 0 PASS, 1 FAIL, 3 unreadable/mismatch
of format.  Alpha is compared as a channel but excluded from luminance.
"""
import argparse
import hashlib
import json
import os
import struct
import sys
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ab_common as ab  # noqa: E402

CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
IQ_MAX_OVER_FLOOR_PCT = 0.1     # % pixels >8/255 beyond A/A floor
IQ_MAX_EXPOSURE_PCT = 1.0       # mean luminance shift


class Image:
    def __init__(self, width, height, channels, pixels, high_precision=False):
        """pixels: bytes, 8-bit per channel, row-major, no padding."""
        self.width, self.height, self.channels = width, height, channels
        self.pixels = pixels
        self.high_precision = high_precision

    @property
    def pixel_hash(self):
        return hashlib.sha256(
            f"{self.width}x{self.height}x{self.channels}:".encode()
            + self.pixels).hexdigest()


def _paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    return a if (pa <= pb and pa <= pc) else b if pb <= pc else c


def _unfilter(raw, width, height, bpp, row_bytes):
    out = bytearray(height * row_bytes)
    prev = bytearray(row_bytes)
    pos = 0
    for y in range(height):
        ftype = raw[pos]
        pos += 1
        line = bytearray(raw[pos:pos + row_bytes])
        pos += row_bytes
        if ftype == 1:
            for i in range(bpp, row_bytes):
                line[i] = (line[i] + line[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(row_bytes):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                up_left = prev[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + _paeth(left, prev[i], up_left)) & 0xFF
        elif ftype != 0:
            raise ValueError(f"unknown PNG filter {ftype}")
        out[y * row_bytes:(y + 1) * row_bytes] = line
        prev = line
    return bytes(out)


def _unpack_samples(data, width, height, channels, bit_depth, palette_indices=False):
    """Normalise any PNG sample layout to 8-bit-per-channel bytes."""
    if bit_depth == 8:
        return data
    if bit_depth == 16:  # keep high byte: diffs are judged in /255 units
        return data[0::2]
    # Sub-byte depths (grey/palette): unpack MSB-first, scale to 0..255.
    per_row = (width * channels * bit_depth + 7) // 8
    mask = (1 << bit_depth) - 1
    scale = 1 if palette_indices else 255 // mask
    out = bytearray(width * height * channels)
    idx = 0
    for y in range(height):
        row = data[y * per_row:(y + 1) * per_row]
        acc, bits = 0, 0
        for byte in row:
            acc, bits = (acc << 8) | byte, bits + 8
            while bits >= bit_depth and idx < (y + 1) * width * channels:
                bits -= bit_depth
                out[idx] = ((acc >> bits) & mask) * scale
                idx += 1
    return bytes(out)


def decode_png(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    pos, idat, palette, trns = 8, bytearray(), None, None
    width = height = bit_depth = colour = interlace = None
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        ctype = data[pos + 4:pos + 8]
        chunk = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            (width, height, bit_depth, colour, _comp, _filt,
             interlace) = struct.unpack(">IIBBBBB", chunk)
        elif ctype == b"PLTE":
            palette = chunk
        elif ctype == b"tRNS":
            trns = chunk
        elif ctype == b"IDAT":
            idat += chunk
        elif ctype == b"IEND":
            break
    if not width or not height or bit_depth not in {
            0: (1, 2, 4, 8, 16), 2: (8, 16), 3: (1, 2, 4, 8),
            4: (8, 16), 6: (8, 16)}.get(colour, ()):
        raise ValueError("invalid PNG dimensions, colour type or depth")
    if colour not in CHANNELS:
        raise ValueError(f"unsupported PNG colour type {colour}")
    if interlace:
        raise ValueError("interlaced (Adam7) PNG: install Pillow for the "
                         "optional fallback, or save non-interlaced")
    channels = CHANNELS[colour]
    row_bytes = (width * channels * bit_depth + 7) // 8
    bpp = max(1, (channels * bit_depth + 7) // 8)
    raw = zlib.decompress(bytes(idat))
    if len(raw) < height * (row_bytes + 1):
        raise ValueError("truncated PNG image data")
    packed = _unfilter(raw, width, height, bpp, row_bytes)
    samples = _unpack_samples(packed, width, height, channels, bit_depth,
                              palette_indices=(colour == 3))
    if trns is not None and colour in (0, 2):
        if len(trns) != 2 * channels:
            raise ValueError("invalid PNG transparency key")
        key = struct.unpack(">" + "H" * channels, trns)
        if any(v >= 1 << bit_depth for v in key):
            raise ValueError("PNG transparency key outside native sample range")
        # Transparency is decided at native sample precision, before the
        # 16-bit high-byte projection or a packed-grey sample's expansion.
        native = (packed if bit_depth >= 8 else _unpack_samples(
            packed, width, height, channels, bit_depth, palette_indices=True))
        step = 2 if bit_depth == 16 else 1
        key_bytes = b"".join(v.to_bytes(step, "big") for v in key)
        out = bytearray(width * height * (channels + 1))
        for i in range(width * height):
            src, dest = i * channels, i * (channels + 1)
            out[dest:dest + channels] = samples[src:src + channels]
            out[dest + channels] = 0 if native[src*step:(src+channels)*step] == key_bytes else 255
        return Image(width, height, channels + 1, bytes(out), bit_depth > 8)
    if colour == 3:  # palette indices -> RGB (alpha from tRNS if present)
        if not palette or len(palette) % 3 or len(palette) > 768:
            raise ValueError("invalid or missing PNG palette")
        if any(idx >= len(palette) // 3 for idx in samples):
            raise ValueError("PNG palette index outside PLTE")
        out = bytearray(width * height * (4 if trns else 3))
        step = 4 if trns else 3
        for i, idx in enumerate(samples):
            out[i * step:i * step + 3] = palette[idx * 3:idx * 3 + 3]
            if trns:
                out[i * step + 3] = trns[idx] if idx < len(trns) else 255
        return Image(width, height, step, bytes(out))
    return Image(width, height, channels, samples, bit_depth > 8)


def decode_pnm(data):
    tokens, pos = [], 0
    while len(tokens) < 4:
        while pos < len(data) and chr(data[pos]) in " \t\r\n":
            pos += 1
        if data[pos:pos + 1] == b"#":
            pos = data.index(b"\n", pos)
            continue
        start = pos
        while pos < len(data) and chr(data[pos]) not in " \t\r\n":
            pos += 1
        tokens.append(data[start:pos].decode())
    magic, width, height, maxval = (tokens[0], int(tokens[1]),
                                    int(tokens[2]), int(tokens[3]))
    channels = 3 if magic in ("P3", "P6") else 1
    if magic not in ("P2", "P3", "P5", "P6") or min(width, height) < 1 or not 1 <= maxval <= 65535:
        raise ValueError("invalid PNM header")
    count = width * height * channels
    if magic in ("P5", "P6"):
        pos += 1  # one delimiter, then binary pixels (which may start with whitespace)
        step = 2 if maxval > 255 else 1
        raw = data[pos:pos + count * step]
        if len(raw) != count * step:
            raise ValueError("truncated PNM data")
        vals = (v[0] for v in struct.iter_unpack(">H", raw)) if step == 2 else raw
    else:
        tokens = data[pos:].split()[:count]
        if len(tokens) != count:
            raise ValueError("truncated PNM data")
        vals = map(int, tokens)
    samples = bytearray()
    for v in vals:
        if not 0 <= v <= maxval:
            raise ValueError("PNM sample exceeds maxval")
        samples.append((v * 255 + maxval // 2) // maxval)
    return Image(width, height, channels, bytes(samples), maxval > 255)



def load_image(path):
    with open(path, "rb") as fh:
        data = fh.read()
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        # Pillow is optional only for otherwise unsupported Adam7 inputs.
        # Never silently reinterpret malformed or lossy formats as captures.
        try:
            img = decode_png(data)
        except ValueError as exc:
            if not str(exc).startswith("interlaced (Adam7)"):
                raise
            try:
                from PIL import Image as PILImage
                import io
            except ImportError:
                raise ValueError(str(exc)) from exc
            with PILImage.open(io.BytesIO(data)) as original:
                if original.format != "PNG":
                    raise ValueError("not a PNG")
                if data[24] > 8:
                    raise ValueError("16-bit Adam7 PNG cannot be certified after Pillow downconversion")
                img = original.convert("RGBA")
                img = Image(img.width, img.height, 4, img.tobytes())
    elif data[:2] in (b"P2", b"P3", b"P5", b"P6"):
        img = decode_pnm(data)
    else:
        raise ValueError("not PNG or PPM/PGM")
    return img, hashlib.sha256(data).hexdigest()


def _luminance(img):
    px, ch = img.pixels, img.channels
    if ch == 1:
        return sum(px) / len(px)
    total = 0.0
    for i in range(0, len(px), ch):
        total += 0.299 * px[i] + 0.587 * px[i + 1] + 0.114 * px[i + 2] \
            if ch >= 3 else px[i]
    return total / (len(px) // ch)


def diff_images(a, b):
    if (a.width, a.height) != (b.width, b.height):
        return {"dimension_mismatch": [f"{a.width}x{a.height}",
                                       f"{b.width}x{b.height}"],
                "verdict": "FAIL"}
    # Compare on RGB(A): promote grey to RGB so channel counts can differ.
    def rgb(img):
        if img.channels >= 3:
            return img.pixels, img.channels
        ch = 4 if img.channels == 2 else 3
        out = bytearray(img.width * img.height * ch)
        for i, v in enumerate(img.pixels[::img.channels]):
            start = i * ch
            out[start:start+3] = bytes((v, v, v))
            if ch == 4:
                out[start+3] = img.pixels[i*2+1]
        return bytes(out), ch
    pa, ca = rgb(a)
    pb, cb = rgb(b)
    ch = max(ca, cb)
    if ca != cb:  # pad missing alpha as opaque
        def pad(px, c):
            if c == ch:
                return px
            out = bytearray(len(px) // c * ch)
            for i in range(len(px) // c):
                out[i * ch:i * ch + c] = px[i * c:(i + 1) * c]
                out[i * ch + ch - 1] = 255
            return bytes(out)
        pa, pb = pad(pa, ca), pad(pb, cb)
    n = a.width * a.height
    over1 = over8 = 0
    max_diff = 0
    abs_sum = 0
    for i in range(n):
        d = 0
        for c in range(ch):
            dd = abs(pa[i * ch + c] - pb[i * ch + c])
            abs_sum += dd
            if dd > d:
                d = dd
        if d > max_diff:
            max_diff = d
        if d > 1:
            over1 += 1
        if d > 8:
            over8 += 1
    lum_a, lum_b = _luminance(a), _luminance(b)
    return {
        "width": a.width, "height": a.height, "pixels": n,
        "exact_pixel_match": not (a.high_precision or b.high_precision) and max_diff == 0,
        "high_precision": a.high_precision or b.high_precision,
        "pct_pixels_over_1": 100.0 * over1 / n,
        "pct_pixels_over_8": 100.0 * over8 / n,
        "max_channel_diff": max_diff,
        "mean_abs_channel_diff": abs_sum / (n * ch),
        "mean_luminance_a": lum_a, "mean_luminance_b": lum_b,
        "exposure_delta_pct": (100.0 * (lum_b - lum_a) / lum_a
                               if lum_a else (float("inf") if lum_b else 0.0)),
    }


def judge_iq(diff, floor=None, expect_exact=False):
    """Section-6 gate.  Returns (verdict, reasons)."""
    reasons = []
    if diff.get("dimension_mismatch"):
        return "FAIL", [f"render/output size changed "
                        f"{diff['dimension_mismatch']} (IQ hard fail)"]
    if expect_exact and (diff.get("high_precision") or (floor and floor.get("high_precision"))):
        return "FAIL", ["8-bit display metrics cannot prove exact higher-precision equality"]
    floor_over8 = floor["pct_pixels_over_8"] if floor else 0.0
    floor_over1 = floor["pct_pixels_over_1"] if floor else 0.0
    over_floor = diff["pct_pixels_over_8"] - floor_over8
    reasons.append(
        f"pixels >8/255: {diff['pct_pixels_over_8']:.4f}% "
        f"(A/A floor {floor_over8:.4f}%, excess {over_floor:+.4f}%, "
        f"allowed +{IQ_MAX_OVER_FLOOR_PCT}%)")
    reasons.append(
        f"pixels >1/255: {diff['pct_pixels_over_1']:.4f}% "
        f"(floor {floor_over1:.4f}%); max channel diff "
        f"{diff['max_channel_diff']}/255; exposure "
        f"{diff['exposure_delta_pct']:+.3f}% (allowed "
        f"+/-{IQ_MAX_EXPOSURE_PCT}%)")
    if over_floor > IQ_MAX_OVER_FLOOR_PCT:
        return "FAIL", reasons + ["IQ hard fail: diff beyond A/A floor"]
    if abs(diff["exposure_delta_pct"]) > IQ_MAX_EXPOSURE_PCT:
        return "FAIL", reasons + ["IQ hard fail: exposure shift"]
    if expect_exact and not diff["exact_pixel_match"] and (
            diff["pct_pixels_over_1"] > floor_over1
            or diff["max_channel_diff"] > (floor["max_channel_diff"]
                                           if floor else 0)):
        return "FAIL", reasons + [
            "exact-hash class patch differs beyond A/A floor: bug, "
            "not a trade-off"]
    return "PASS", reasons


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("a")
    p.add_argument("b")
    p.add_argument("--aa-a", help="A/A floor pair, first capture")
    p.add_argument("--aa-b", help="A/A floor pair, second capture")
    p.add_argument("--expect-exact", action="store_true")
    p.add_argument("--json")
    args = p.parse_args(argv)
    try:
        img_a, hash_a = load_image(args.a)
        img_b, hash_b = load_image(args.b)
        floor = None
        if bool(args.aa_a) != bool(args.aa_b):
            print("--aa-a and --aa-b must be given together",
                  file=sys.stderr)
            return 3
        if args.aa_a:
            floor = diff_images(load_image(args.aa_a)[0],
                                load_image(args.aa_b)[0])
            if floor.get("dimension_mismatch") or (floor["width"], floor["height"]) != (img_a.width, img_a.height):
                print("A/A floor dimensions do not match the A/B capture", file=sys.stderr)
                return 3
    except (OSError, ValueError, struct.error, zlib.error) as exc:
        print(str(exc), file=sys.stderr)
        return 3
    diff = diff_images(img_a, img_b)
    verdict, reasons = judge_iq(diff, floor, args.expect_exact)
    print(f"A {os.path.basename(args.a)} sha256={hash_a[:16]} "
          f"pixels={img_a.pixel_hash[:16]} {img_a.width}x{img_a.height}")
    print(f"B {os.path.basename(args.b)} sha256={hash_b[:16]} "
          f"pixels={img_b.pixel_hash[:16]} {img_b.width}x{img_b.height}")
    for r in reasons:
        print(f"  {r}")
    if not floor:
        print("  note: no A/A floor supplied; thresholds vs zero "
              "(capture an A/A pair -- section 6)")
    print(f"IQ VERDICT: {verdict}")
    if args.json:
        with open(args.json, "w", encoding="utf-8") as fh:
            fh.write(ab.dump_json({"diff": diff, "aa_floor": floor,
                                   "verdict": verdict,
                                   "reasons": reasons}))
    return 0 if verdict == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
