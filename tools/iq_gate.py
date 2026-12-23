#!/usr/bin/env python3
"""Screenshot image-quality gate for LumeGX-RDNA1 A/B work (stdlib only).

Purpose: prove a performance patch did not buy fps with image quality.
Implements the screenshot gate in the A/B checklist: full-resolution
lossless captures, an A/A nondeterminism floor, exact-hash expectation for
pure CPU/bookkeeping patches, and hard-fail thresholds relative to that
floor (default: >0.1% more pixels differing by >8/255 than A/A, or >1%
mean-luminance/exposure shift, is a fail). A fail means "IQ tradeoff",
whatever the frame times did. RDNA1 support and zero IQ sacrifice are the
project rules this tool exists to enforce; it changes no rendering.

Formats: PNG (8/16-bit grey, grey+alpha, RGB, RGBA, palette; non-
interlaced), PPM/PGM (P2/P3/P5/P6), uncompressed 24/32-bit BMP.
Alpha is compared only with --include-alpha (screenshots are opaque;
alpha often carries unrelated data).

Exit codes: 0 = pass, 1 = IQ fail, 2 = usage/input error.

Licence: GPL-3.0-or-later, same as the project (see LICENSE/NOTICE).
Written for this project; no third-party code.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import struct
import sys
import zlib
from dataclasses import asdict, dataclass, fields
from pathlib import Path

# ---------------------------------------------------------------- images

@dataclass
class Image:
    width: int
    height: int
    # RGB triplets, 8-bit, row-major, no padding. Alpha kept separately.
    rgb: bytes
    alpha: bytes | None = None
    source: str = ""
    high_precision: bool = False  # metrics are display-normalised to 8 bits

    # Encoded RGB alone is not displayed colour if the transfer/profile differs.
    colour_chunks: tuple = ()

    @property
    def pixels(self) -> int:
        return self.width * self.height

    def pixel_hash(self, include_alpha: bool = False) -> str:
        h = hashlib.sha256()
        h.update(struct.pack(">II", self.width, self.height))
        h.update(self.rgb)
        if include_alpha:
            h.update(self.alpha if self.alpha is not None else bytes([255]) * self.pixels)
        return h.hexdigest()


class ImageError(ValueError):
    pass


def _unfilter(raw: bytes, width: int, height: int, bpp: int) -> bytes:
    stride = width * bpp
    if len(raw) != height * (stride + 1):
        raise ImageError("truncated PNG pixel data")
    out = bytearray(height * stride)
    prev = bytearray(stride)
    pos = 0
    for y in range(height):
        ftype = raw[pos]
        pos += 1
        line = bytearray(raw[pos:pos + stride])
        pos += stride
        if ftype == 0:
            pass
        elif ftype == 1:  # Sub
            for i in range(bpp, stride):
                line[i] = (line[i] + line[i - bpp]) & 0xFF
        elif ftype == 2:  # Up
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:  # Average
            for i in range(stride):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:  # Paeth
            for i in range(stride):
                a = line[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 0xFF
        else:
            raise ImageError(f"unknown PNG filter {ftype}")
        out[y * stride:(y + 1) * stride] = line
        prev = line
    return bytes(out)


def read_png(data: bytes, source: str) -> Image:
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ImageError(f"{source}: not a PNG")
    pos = 8
    ihdr = None
    palette = b""
    trns = b""
    idat = bytearray()
    colour_chunks = {}
    ended = False
    while pos + 8 <= len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        ctype = data[pos + 4:pos + 8]
        chunk = data[pos + 8:pos + 8 + length]
        if pos + 12 + length > len(data):
            raise ImageError(f"{source}: truncated PNG chunk")
        crc = struct.unpack_from(">I", data, pos + 8 + length)[0]
        if zlib.crc32(ctype + chunk) & 0xffffffff != crc:
            raise ImageError(f"{source}: PNG checksum mismatch")
        # Refuse to silently compare encoded samples using unequal display metadata.
        if ctype in (b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"cICP", b"mDCV", b"cLLI", b"sBIT"):
            if ctype in colour_chunks:
                raise ImageError(f"{source}: duplicate PNG colour metadata")
            colour_chunks[ctype] = hashlib.sha256(chunk).digest()
        if ctype == b"IHDR":
            if ihdr is not None or pos != 8 or length != 13:
                raise ImageError(f"{source}: invalid PNG IHDR")
            ihdr = struct.unpack(">IIBBBBB", chunk)
        elif ctype == b"PLTE":
            palette = chunk
        elif ctype == b"tRNS":
            trns = chunk
        elif ctype == b"IDAT":
            idat += chunk
        elif ctype == b"IEND":
            ended = length == 0
            break
        pos += 12 + length
    if ihdr is None or not ended:
        raise ImageError(f"{source}: PNG missing complete IHDR or IEND")
    width, height, depth, color, comp, filt, interlace = ihdr
    if not width or not height or comp != 0 or filt != 0 or (color == 3 and depth != 8):
        raise ImageError(f"{source}: invalid PNG header")
    if interlace:
        raise ImageError(f"{source}: interlaced PNG unsupported; re-export non-interlaced")
    if depth not in (8, 16):
        raise ImageError(f"{source}: PNG bit depth {depth} unsupported (use 8 or 16)")
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(color)
    if channels is None:
        raise ImageError(f"{source}: PNG colour type {color} unsupported")
    try:
        raw = zlib.decompress(bytes(idat))
    except zlib.error as e:
        raise ImageError(f"{source}: PNG inflate failed: {e}") from e
    bytes_per_sample = depth // 8
    bpp = channels * bytes_per_sample
    px = _unfilter(raw, width, height, bpp)
    # Reduce to 8-bit samples (high byte of 16-bit, as displayed).
    key_alpha = None
    if trns and color in (0, 2):
        key = struct.unpack(">" + "H" * channels, trns)
        key_bytes = b"".join(v.to_bytes(bytes_per_sample, "big") for v in key)
        key_alpha = bytes(0 if px[i:i+bpp] == key_bytes else 255 for i in range(0, len(px), bpp))
    if depth == 16:
        px = px[0::2]
    n = width * height
    rgb = bytearray(n * 3)
    alpha = key_alpha
    if color == 0:  # grey
        for i, v in enumerate(px):
            rgb[3 * i:3 * i + 3] = bytes((v, v, v))
    elif color == 2:  # RGB
        rgb[:] = px[:n * 3]
    elif color == 3:  # palette
        if not palette:
            raise ImageError(f"{source}: palette PNG without PLTE")
        for i, idx in enumerate(px):
            if 3 * idx + 3 > len(palette):
                raise ImageError(f"{source}: missing PNG palette entry")
            rgb[3 * i:3 * i + 3] = palette[3 * idx:3 * idx + 3]
        if trns:
            alpha = bytes(trns[i] if i < len(trns) else 255 for i in px)
    elif color == 4:  # grey+alpha
        for i in range(n):
            v = px[2 * i]
            rgb[3 * i:3 * i + 3] = bytes((v, v, v))
        alpha = px[1::2]
    elif color == 6:  # RGBA
        for i in range(n):
            rgb[3 * i:3 * i + 3] = px[4 * i:4 * i + 3]
        alpha = px[3::4]
    return Image(width, height, bytes(rgb), alpha, source, depth > 8, tuple(sorted(colour_chunks.items())))


def read_pnm(data: bytes, source: str) -> Image:
    tokens: list[bytes] = []
    pos = 0
    while len(tokens) < 4:
        while pos < len(data) and data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while pos < len(data) and data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while pos < len(data) and not data[pos:pos + 1].isspace():
            pos += 1
        tokens.append(data[start:pos])
    magic = tokens[0].decode("ascii", "replace")
    if magic not in ("P2", "P3", "P5", "P6"):
        raise ImageError(f"{source}: unsupported PNM magic {magic}")
    width, height, maxval = (int(t) for t in tokens[1:4])
    channels = 3 if magic in ("P3", "P6") else 1
    if width <= 0 or height <= 0 or not 1 <= maxval <= 65535:
        raise ImageError(f"{source}: invalid PNM dimensions/maxval")
    n = width * height * channels
    if magic in ("P5", "P6"):
        if not data[pos:pos+1].isspace():
            raise ImageError(f"{source}: missing PNM header separator")
        pos += 1  # Exactly one separator; the first raster byte can itself be whitespace.
        step = 2 if maxval > 255 else 1
        body = data[pos:pos + n * step]
        if len(body) != n * step:
            raise ImageError(f"{source}: truncated PNM data")
        vals = (v[0] for v in struct.iter_unpack(">H", body)) if step == 2 else body
    else:
        parts = data[pos:].split()[:n]
        if len(parts) != n:
            raise ImageError(f"{source}: truncated PNM data")
        vals = map(int, parts)
    samples = bytearray()
    for v in vals:
        if not 0 <= v <= maxval:
            raise ImageError(f"{source}: PNM sample exceeds maxval")
        samples.append((v * 255 + maxval // 2) // maxval)
    if channels == 3:
        return Image(width, height, bytes(samples[:width * height * 3]),
                     None, source, maxval > 255)
    rgb = bytearray(width * height * 3)
    for i, v in enumerate(samples):
        rgb[3 * i:3 * i + 3] = bytes((v, v, v))
    return Image(width, height, bytes(rgb), None, source, maxval > 255)


def read_bmp(data: bytes, source: str) -> Image:
    if data[:2] != b"BM" or len(data) < 54:
        raise ImageError(f"{source}: not a BMP")
    (offset,) = struct.unpack("<I", data[10:14])
    (dib,) = struct.unpack("<I", data[14:18])
    if dib < 40:
        raise ImageError(f"{source}: BMP DIB header too old")
    width, height = struct.unpack("<ii", data[18:26])
    planes, bpp = struct.unpack("<HH", data[26:30])
    (compression,) = struct.unpack("<I", data[30:34])
    if planes != 1 or bpp not in (24, 32) or compression != 0:
        raise ImageError(f"{source}: only uncompressed 24/32-bit BMP supported")
    top_down = height < 0
    height = abs(height)
    row = ((bpp * width + 31) // 32) * 4
    rgb = bytearray(width * height * 3)
    alpha = bytearray(width * height) if bpp == 32 else None
    step = bpp // 8
    for y in range(height):
        src_y = y if top_down else height - 1 - y
        base = offset + src_y * row
        for x in range(width):
            p = base + x * step
            if p + step > len(data):
                raise ImageError(f"{source}: truncated BMP data")
            b, g, r = data[p], data[p + 1], data[p + 2]
            i = y * width + x
            rgb[3 * i:3 * i + 3] = bytes((r, g, b))
            if alpha is not None:
                alpha[i] = data[p + 3]
    return Image(width, height, bytes(rgb),
                 bytes(alpha) if alpha is not None else None, source)


def read_image(path: str | Path) -> Image:
    p = Path(path)
    try:
        data = p.read_bytes()
    except OSError as e:
        raise ImageError(str(e)) from e
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return read_png(data, str(p))
    if data[:2] in (b"P2", b"P3", b"P5", b"P6"):
        return read_pnm(data, str(p))
    if data[:2] == b"BM":
        return read_bmp(data, str(p))
    raise ImageError(f"{p}: unsupported format (PNG, PPM/PGM, BMP); "
                     "capture lossless PNG for the gate")


def write_ppm(path: str | Path, width: int, height: int, rgb: bytes) -> None:
    Path(path).write_bytes(f"P6\n{width} {height}\n255\n".encode() + rgb)

# ---------------------------------------------------------------- metrics

@dataclass
class Region:
    name: str
    x: int
    y: int
    w: int
    h: int

    @classmethod
    def parse(cls, text: str) -> "Region":
        m = re.fullmatch(r"([^:=]+)[:=](\d+),(\d+),(\d+),(\d+)", text)
        if not m:
            raise ImageError(f"bad --region {text!r}; want name:x,y,w,h")
        name, x, y, w, h = m.group(1), *(int(v) for v in m.groups()[1:])
        if w <= 0 or h <= 0:
            raise ImageError(f"bad --region {text!r}; w/h must be > 0")
        return cls(name, x, y, w, h)


@dataclass
class Metrics:
    pixels: int
    gt1_pct: float
    gt8_pct: float
    gt_custom_pct: float
    custom_threshold: int
    max_channel_diff: int
    mean_abs_diff: float
    rmse: float
    psnr_db: float | None  # None = identical
    mean_luminance_a: float
    mean_luminance_b: float
    luminance_delta_pct: float  # (B-A)/A * 100; inf if A black and B not
    mean_rgb_a: list[float]
    mean_rgb_b: list[float]
    diff_bbox: list[int] | None  # [x0,y0,x1,y1] inclusive, pixels >8
    alpha_max_diff: int | None = None
    high_precision: bool = False

    def to_dict(self) -> dict:
        d = self.__dict__.copy()
        for k, v in d.items():
            if isinstance(v, float):
                d[k] = v if math.isfinite(v) else str(v)
        return d


def compare_images(a: Image, b: Image, custom_threshold: int = 32,
                   region: Region | None = None,
                   include_alpha: bool = False) -> Metrics:
    if a.colour_chunks != b.colour_chunks:
        raise ImageError("image colour profiles/transfer metadata differ; encoded RGB equality cannot establish displayed parity")
    if (a.width, a.height) != (b.width, b.height):
        raise ImageError(
            f"dimension mismatch: {a.source} is {a.width}x{a.height}, "
            f"{b.source} is {b.width}x{b.height} -- a render/output size "
            "change is itself an IQ hard fail; do not rescale to compare")
    x0, y0, w, h = 0, 0, a.width, a.height
    if region is not None:
        x0, y0, w, h = region.x, region.y, region.w, region.h
        if x0 + w > a.width or y0 + h > a.height:
            raise ImageError(
                f"region {region.name} {x0},{y0},{w},{h} exceeds "
                f"{a.width}x{a.height}")
    n = w * h
    gt1 = gt8 = gtc = 0
    maxd = 0
    sum_abs = 0
    sum_sq = 0
    lum_a = lum_b = 0.0
    sum_a = [0, 0, 0]
    sum_b = [0, 0, 0]
    bbox = None
    alpha_max = 0 if include_alpha else None
    ra, rb = a.rgb, b.rgb
    for yy in range(y0, y0 + h):
        base = (yy * a.width + x0) * 3
        for xx in range(x0, x0 + w):
            i = base + (xx - x0) * 3
            d0 = abs(ra[i] - rb[i])
            d1 = abs(ra[i + 1] - rb[i + 1])
            d2 = abs(ra[i + 2] - rb[i + 2])
            dmax = d0 if d0 >= d1 else d1
            if d2 > dmax:
                dmax = d2
            if dmax > 1:
                gt1 += 1
            if dmax > 8:
                gt8 += 1
                if bbox is None:
                    bbox = [xx, yy, xx, yy]
                else:
                    if xx < bbox[0]:
                        bbox[0] = xx
                    if yy < bbox[1]:
                        bbox[1] = yy
                    if xx > bbox[2]:
                        bbox[2] = xx
                    if yy > bbox[3]:
                        bbox[3] = yy
            if dmax > custom_threshold:
                gtc += 1
            if dmax > maxd:
                maxd = dmax
            sum_abs += d0 + d1 + d2
            sum_sq += d0 * d0 + d1 * d1 + d2 * d2
            for c in range(3):
                sum_a[c] += ra[i + c]
                sum_b[c] += rb[i + c]
            lum_a += 0.2126 * ra[i] + 0.7152 * ra[i + 1] + 0.0722 * ra[i + 2]
            lum_b += 0.2126 * rb[i] + 0.7152 * rb[i + 1] + 0.0722 * rb[i + 2]
            if alpha_max is not None:
                pi = yy * a.width + xx
                ad = abs((255 if a.alpha is None else a.alpha[pi]) -
                         (255 if b.alpha is None else b.alpha[pi]))
                if ad > alpha_max:
                    alpha_max = ad
    mean_lum_a = lum_a / n
    mean_lum_b = lum_b / n
    if mean_lum_a > 0:
        lum_pct = (mean_lum_b - mean_lum_a) / mean_lum_a * 100.0
    else:
        lum_pct = 0.0 if mean_lum_b == 0 else math.inf
    rmse = math.sqrt(sum_sq / (3 * n))
    psnr = None if rmse == 0 else 20.0 * math.log10(255.0 / rmse)
    return Metrics(
        pixels=n,
        gt1_pct=100.0 * gt1 / n,
        gt8_pct=100.0 * gt8 / n,
        gt_custom_pct=100.0 * gtc / n,
        custom_threshold=custom_threshold,
        max_channel_diff=maxd,
        mean_abs_diff=sum_abs / (3 * n),
        rmse=rmse,
        psnr_db=psnr,
        mean_luminance_a=mean_lum_a,
        mean_luminance_b=mean_lum_b,
        luminance_delta_pct=lum_pct,
        mean_rgb_a=[s / n for s in sum_a],
        mean_rgb_b=[s / n for s in sum_b],
        diff_bbox=bbox,
        alpha_max_diff=alpha_max, high_precision=a.high_precision or b.high_precision,
    )


def diff_image(a: Image, b: Image, gain: int = 8) -> bytes:
    """Amplified absolute difference as RGB bytes (for eyeballing)."""
    out = bytearray(len(a.rgb))
    for i in range(len(a.rgb)):
        v = abs(a.rgb[i] - b.rgb[i]) * gain
        out[i] = 255 if v > 255 else v
    return bytes(out)

# ---------------------------------------------------------------- gate

@dataclass
class Gate:
    # Excess over the A/A floor, in percentage points of pixels.
    max_excess_gt8_pct: float = 0.1
    max_excess_gt1_pct: float | None = None
    max_exposure_pct: float = 1.0
    exact: bool = False  # bookkeeping patches: identical beyond A/A floor


RECEIPT_SCHEMA = "lumegx-iq-v4"
POLICY_ID = "lumegx-display-aa-v1"


def receipt_policy(gate, args):
    return {"id": POLICY_ID, "gate": asdict(gate), "threshold": args.threshold,
            "include_alpha": args.include_alpha, "allow_no_aa": getattr(args, "allow_no_aa", False)}


def _number(v, low=None, high=None):
    return (type(v) in (int, float) and math.isfinite(v)
            and (low is None or v >= low) and (high is None or v <= high))


def claim_gate(p):
    """Permit only the versioned standard gate or a strictly tighter variant."""
    keys = {"id", "gate", "threshold", "include_alpha", "allow_no_aa"}
    if not isinstance(p, dict) or set(p) != keys or p["id"] != POLICY_ID:
        raise ImageError("missing or unknown IQ policy")
    if (type(p["threshold"]) is not int or not 0 <= p["threshold"] <= 255
            or type(p["include_alpha"]) is not bool or p["allow_no_aa"] is not False):
        raise ImageError("invalid IQ policy flags or waived A/A requirement")
    limits = p["gate"]
    if not isinstance(limits, dict) or set(limits) != {f.name for f in fields(Gate)}:
        raise ImageError("incomplete or unknown IQ gate")
    gate = Gate(**limits)
    default = Gate()
    if (not _number(gate.max_excess_gt8_pct, 0, default.max_excess_gt8_pct)
            or not _number(gate.max_exposure_pct, 0, default.max_exposure_pct)
            or (gate.max_excess_gt1_pct is not None and not _number(gate.max_excess_gt1_pct, 0, 100))
            or type(gate.exact) is not bool):
        raise ImageError("relaxed or invalid IQ gate is screening only")
    return gate


def _claim_metrics(raw, policy):
    if not isinstance(raw, dict) or set(raw) != {f.name for f in fields(Metrics)}:
        raise ImageError("IQ metrics missing or unknown")
    m = Metrics(**raw)
    if (type(m.pixels) is not int or m.pixels < 1 or type(m.high_precision) is not bool
            or type(m.custom_threshold) is not int or m.custom_threshold != policy["threshold"]
            or not all(_number(x, 0, 100) for x in (m.gt1_pct, m.gt8_pct, m.gt_custom_pct))
            or m.gt8_pct > m.gt1_pct or type(m.max_channel_diff) is not int
            or not 0 <= m.max_channel_diff <= 255 or not _number(m.luminance_delta_pct)
            or not all(_number(x, 0, 255.0000001) for x in
                       (m.mean_luminance_a, m.mean_luminance_b, m.mean_abs_diff, m.rmse))
            or (m.psnr_db is not None and not _number(m.psnr_db))
            or (m.alpha_max_diff is not None) != policy["include_alpha"]
            or (m.alpha_max_diff is not None and (type(m.alpha_max_diff) is not int
                                                   or not 0 <= m.alpha_max_diff <= 255))
            or not all(isinstance(rgb, list) and len(rgb) == 3
                       and all(_number(x, 0, 255) for x in rgb)
                       for rgb in (m.mean_rgb_a, m.mean_rgb_b))
            or (m.diff_bbox is not None and not (isinstance(m.diff_bbox, list)
                and len(m.diff_bbox) == 4 and all(type(x) is int and x >= 0 for x in m.diff_bbox)))):
        raise ImageError("invalid IQ metrics")
    if m.mean_luminance_a == 0:
        if m.mean_luminance_b != 0:
            raise ImageError("unbounded exposure change")
        change = 0.
    else:
        change = (m.mean_luminance_b - m.mean_luminance_a) / m.mean_luminance_a * 100
    if not math.isclose(change, m.luminance_delta_pct, abs_tol=1e-9):
        raise ImageError("IQ exposure metrics inconsistent")
    return m


def verify_claim_receipt(report):
    """Re-judge raw per-pair metrics. A PASS label (even hash-bound) is not a policy."""
    if not isinstance(report, dict) or report.get("schema") != RECEIPT_SCHEMA:
        raise ImageError("unsupported IQ receipt schema; regenerate using corrected iq_gate.py")
    kind = report.get("kind")
    if kind not in ("pair-dir", "burst") or report.get("verdict") != "PASS":
        raise ImageError("not a passing pair-dir/burst IQ receipt")
    policy = report.get("policy")
    gate = claim_gate(policy)
    details = report.get("pairs" if kind == "pair-dir" else "per_frame")
    if not isinstance(details, list) or len(details) < (1 if kind == "pair-dir" else 2):
        raise ImageError("incomplete IQ capture set")
    groups = {}
    for item in details:
        if not isinstance(item, dict) or item.get("verdict") != "PASS" or item.get("fail_reasons") != []:
            raise ImageError("missing or failed IQ capture")
        key = item.get("key" if kind == "pair-dir" else "frame")
        match = re.fullmatch(r"([a-z0-9-]+)__([a-z0-9][a-z0-9-]*)__"
                             r"(tier[ABC])__(\d{1,3})", key) if isinstance(key, str) else None
        if match is None:
            raise ImageError("claims require canonical route, marker, tier and sequence for each IQ capture")
        route, marker, tier, sequence = match.groups()
        frame = int(sequence)
        if route not in ROUTES or frame < 1:
            raise ImageError("unknown IQ route or frame number")
        size = item.get("size")
        if not (isinstance(size, list) and len(size) == 2 and all(type(n) is int and n > 0 for n in size)):
            raise ImageError("missing or invalid capture dimensions")
        width, height = size
        seqs = groups.setdefault((route, tier, width, height, marker), set())
        if frame in seqs:
            raise ImageError("duplicate IQ capture sequence")
        seqs.add(frame)
        m = _claim_metrics(item.get("metrics"), policy)
        floor = _claim_metrics(item.get("aa_floor"), policy) if kind == "pair-dir" else None
        if m.pixels != width * height:
            raise ImageError("IQ raster dimensions and pixel count disagree")
        if floor and floor.pixels != m.pixels:
            raise ImageError("IQ floor size differs")
        reasons = judge(m, floor, gate)
        if reasons:
            raise ImageError(f"{key}: IQ measurements fail the declared gate: {'; '.join(reasons)}")
    if kind == "burst" and any(len(frames) < 2 for frames in groups.values()):
        raise ImageError("each burst requires at least two frames of the same route, marker, tier and size")
    return kind, {group[:4] for group in groups}


def judge(m: Metrics, floor: Metrics | None, gate: Gate) -> list[str]:
    """Return failure reasons; empty list = pass."""
    reasons: list[str] = []
    f8 = floor.gt8_pct if floor else 0.0
    f1 = floor.gt1_pct if floor else 0.0
    if m.alpha_max_diff is not None and m.alpha_max_diff > (
            (floor.alpha_max_diff or 0) if floor else 0):
        reasons.append("alpha changed beyond the A/A floor")
    if gate.exact and (m.high_precision or (floor and floor.high_precision)):
        reasons.append("8-bit display metrics cannot establish exact higher-precision equality")
    if gate.exact:
        if m.gt1_pct > f1 or m.max_channel_diff > (floor.max_channel_diff if floor else 0):
            reasons.append(
                f"exact-hash class: diff beyond A/A floor "
                f"(>1/255 {m.gt1_pct:.4f}% vs floor {f1:.4f}%, "
                f"max channel diff {m.max_channel_diff}) -- a bug, not a trade-off")
    excess8 = m.gt8_pct - f8
    if excess8 > gate.max_excess_gt8_pct:
        reasons.append(
            f">8/255 pixels {m.gt8_pct:.4f}% exceed A/A floor {f8:.4f}% "
            f"by {excess8:.4f}pp (allowed {gate.max_excess_gt8_pct}pp)")
    if gate.max_excess_gt1_pct is not None:
        excess1 = m.gt1_pct - f1
        if excess1 > gate.max_excess_gt1_pct:
            reasons.append(
                f">1/255 pixels {m.gt1_pct:.4f}% exceed A/A floor {f1:.4f}% "
                f"by {excess1:.4f}pp (allowed {gate.max_excess_gt1_pct}pp)")
    if abs(m.luminance_delta_pct) > gate.max_exposure_pct:
        reasons.append(
            f"mean luminance/exposure shift {m.luminance_delta_pct:+.3f}% "
            f"(allowed ±{gate.max_exposure_pct}%)")
    return reasons

# ------------------------------------------------- naming and manifest

ARMS = ("A", "B", "AA")
ROUTES = ("street-heavy", "drive-stream", "interior", "cut-load", "static-look")
TIERS = ("tierA", "tierB", "tierC")
# Canonical: <arm>__<route>__<marker>__<tier>__<seq>.png
# e.g. B__static-look__night-street__tierA__01.png
# Legacy checklist form A-<marker>.png is also accepted by pair-dir.
CANONICAL_RE = re.compile(
    r"^(A|B|AA)__([a-z0-9-]+)__([a-z0-9][a-z0-9-]*)__(tier[ABC])__(\d{2,3})"
    r"\.(png|ppm|pgm|bmp)$", re.IGNORECASE)
LEGACY_RE = re.compile(r"^(A|B|AA)-(.+)\.(png|ppm|pgm|bmp)$", re.IGNORECASE)
SLUG_RE = re.compile(r"^[a-z0-9][a-z0-9-]*$")


def capture_name(arm: str, route: str, marker: str, tier: str,
                 seq: int = 1, ext: str = "png") -> str:
    if arm not in ARMS:
        raise ImageError(f"arm must be one of {ARMS}")
    if route not in ROUTES:
        raise ImageError(f"route must be one of {ROUTES} (add new routes to "
                         "the route card and this list together)")
    if tier not in TIERS:
        raise ImageError(f"tier must be one of {TIERS}")
    if not SLUG_RE.match(marker):
        raise ImageError("marker must be a lowercase slug, e.g. night-street")
    if not 1 <= seq <= 999:
        raise ImageError("seq must be 1..999")
    return f"{arm}__{route}__{marker}__{tier}__{seq:02d}.{ext}"


def parse_capture_name(name: str) -> dict | None:
    m = CANONICAL_RE.match(name)
    if m:
        return {"arm": m.group(1).upper(), "route": m.group(2),
                "marker": m.group(3), "tier": m.group(4),
                "seq": int(m.group(5)), "key": "__".join(m.groups()[1:5])}
    m = LEGACY_RE.match(name)
    if m:
        return {"arm": m.group(1).upper(), "route": None,
                "marker": m.group(2), "tier": None, "seq": 1,
                "key": m.group(2)}
    return None


# Fields a capture manifest must carry (A/B checklist sections 5-6, 10).
# Redact home/game paths and usernames before sharing; never include
# title memory contents.
MANIFEST_REQUIRED = (
    "build_version", "build_git_hash", "binary_sha256", "gpu", "driver",
    "cpu", "ram_gb", "display_mode", "display_refresh_hz", "tier",
    "settings", "env_gates", "upscaler_kind", "render_size", "output_size",
    "fg_kind", "fg_multiplier", "fps_cap", "route", "cache_states",
    "capture_switches", "started_at", "arm",
)
MANIFEST_SETTING_KEYS = ("texture_level", "lod", "shadow", "ambient")


def check_manifest(obj: object) -> list[str]:
    """Return problems; empty = manifest is evidence-grade."""
    problems: list[str] = []
    if not isinstance(obj, dict):
        return ["manifest is not a JSON object"]
    for key in MANIFEST_REQUIRED:
        if key not in obj or obj[key] in (None, "", {}, []):
            problems.append(f"missing/empty field: {key}")
    settings = obj.get("settings")
    if isinstance(settings, dict):
        for key in MANIFEST_SETTING_KEYS:
            if key not in settings:
                problems.append(f"settings missing {key} (full dump, not just changed ones)")
    elif "settings" in obj:
        problems.append("settings must be an object (full settings dump)")
    caches = obj.get("cache_states")
    if isinstance(caches, dict):
        for key in ("shader_pipeline", "dstorage", "os_file", "in_session"):
            if caches.get(key) not in ("cold", "warm"):
                problems.append(f"cache_states.{key} must be cold|warm")
    elif "cache_states" in obj:
        problems.append("cache_states must be an object")
    if obj.get("arm") not in (None, "A", "B", "AA"):
        problems.append("arm must be A, B or AA")
    if obj.get("tier") not in (None,) + TIERS:
        problems.append(f"tier must be one of {TIERS}")
    if obj.get("route") not in (None,) + ROUTES:
        problems.append(f"route must be one of {ROUTES}")
    sha = obj.get("binary_sha256")
    if isinstance(sha, str) and sha and not re.fullmatch(r"[0-9a-fA-F]{64}", sha):
        problems.append("binary_sha256 must be 64 hex chars")
    for key in ("render_size", "output_size"):
        v = obj.get(key)
        if v is not None and not (isinstance(v, str)
                                  and re.fullmatch(r"\d+x\d+", v)):
            problems.append(f"{key} must look like 1920x1080")
    return problems


MANIFEST_TEMPLATE = {
    "build_version": "", "build_git_hash": "", "binary_sha256": "",
    "gpu": "", "driver": "", "cpu": "", "ram_gb": 0,
    "display_mode": "1920x1080", "display_refresh_hz": 0,
    "tier": "tierA",
    "settings": {"texture_level": 0, "lod": 1.0, "shadow": "",
                 "ambient": "", "_note": "full dump, not just changed ones"},
    "env_gates": {}, "upscaler_kind": "", "render_size": "1920x1080",
    "output_size": "1920x1080", "fg_kind": "off", "fg_multiplier": 1,
    "fps_cap": 0, "route": "static-look",
    "cache_states": {"shader_pipeline": "warm", "dstorage": "warm",
                     "os_file": "warm", "in_session": "warm"},
    "capture_switches": [], "started_at": "", "arm": "A",
    "_redact": "home/game paths and usernames before sharing",
}

# ---------------------------------------------------------------- CLI

def _fmt(m: Metrics) -> str:
    psnr = "inf (identical)" if m.psnr_db is None else f"{m.psnr_db:.2f} dB"
    bbox = m.diff_bbox if m.diff_bbox else "-"
    return (f"pixels={m.pixels}  >1/255={m.gt1_pct:.4f}%  "
            f">8/255={m.gt8_pct:.4f}%  >{m.custom_threshold}/255="
            f"{m.gt_custom_pct:.4f}%  max={m.max_channel_diff}  "
            f"mean|d|={m.mean_abs_diff:.4f}  PSNR={psnr}\n"
            f"  luminance A={m.mean_luminance_a:.3f} B={m.mean_luminance_b:.3f} "
            f"({m.luminance_delta_pct:+.3f}%)  meanRGB A="
            f"{[round(v,2) for v in m.mean_rgb_a]} B="
            f"{[round(v,2) for v in m.mean_rgb_b]}  >8 bbox={bbox}")


def _gate_from_args(args) -> Gate:
    return Gate(max_excess_gt8_pct=args.max_excess_gt8,
                max_excess_gt1_pct=args.max_excess_gt1,
                max_exposure_pct=args.max_exposure, exact=args.exact)


def _add_gate_args(p) -> None:
    p.add_argument("--aa", help="A/A floor capture (same build, second run); "
                                 "thresholds are excess over this floor")
    p.add_argument("--exact", action="store_true",
                   help="exact-hash class (pure CPU/bookkeeping patch): any "
                        "diff beyond the A/A floor fails")
    p.add_argument("--max-excess-gt8", type=float, default=0.1,
                   help="allowed excess %% pixels >8/255 over A/A (default 0.1)")
    p.add_argument("--max-excess-gt1", type=float, default=None,
                   help="allowed excess %% pixels >1/255 over A/A (default off)")
    p.add_argument("--max-exposure", type=float, default=1.0,
                   help="allowed |mean luminance shift| %% (default 1.0)")
    p.add_argument("--threshold", type=int, default=32,
                   help="extra reported threshold /255 (default 32)")
    p.add_argument("--include-alpha", action="store_true")
    p.add_argument("--json", action="store_true", help="machine-readable report")


def cmd_compare(args) -> int:
    a, b = read_image(args.a), read_image(args.b)
    floor = None
    if args.aa:
        floor = compare_images(a, read_image(args.aa), args.threshold,
                               include_alpha=args.include_alpha)
    m = compare_images(a, b, args.threshold, include_alpha=args.include_alpha)
    regions: dict[str, Metrics] = {}
    for text in args.region or []:
        r = Region.parse(text)
        regions[r.name] = compare_images(a, b, args.threshold, r,
                                         args.include_alpha)
    if args.grid:
        cols, rows = (int(v) for v in args.grid.lower().split("x"))
        if cols <= 0 or rows <= 0:
            raise ImageError("--grid must be like 4x3")
        for gy in range(rows):
            for gx in range(cols):
                x = gx * a.width // cols
                y = gy * a.height // rows
                r = Region(f"grid-{gx}-{gy}", x, y,
                           (gx + 1) * a.width // cols - x,
                           (gy + 1) * a.height // rows - y)
                regions[r.name] = compare_images(a, b, args.threshold, r,
                                                 args.include_alpha)
    gate = _gate_from_args(args)
    reasons = judge(m, floor, gate)
    # A named region (e.g. texture crop / HUD) must not hide a local
    # regression inside a passing full frame: judge it on gt8 excess too.
    for name, rm in regions.items():
        if not name.startswith("grid-"):
            rfloor = None
            if args.aa:
                rfloor = compare_images(
                    a, read_image(args.aa), args.threshold,
                    next(Region.parse(t) for t in args.region
                         if Region.parse(t).name == name),
                    args.include_alpha)
            for r in judge(rm, rfloor, gate):
                reasons.append(f"region {name}: {r}")
    if args.diff_out:
        write_ppm(args.diff_out, a.width, a.height,
                  diff_image(a, b, args.diff_gain))
    report = {
        "a": args.a, "b": args.b, "aa": args.aa,
        "size": f"{a.width}x{a.height}",
        "pixel_hash_a": a.pixel_hash(args.include_alpha), "pixel_hash_b": b.pixel_hash(args.include_alpha),
        "exact_pixel_match": not m.high_precision and m.max_channel_diff == 0 and not m.alpha_max_diff,
        "metrics": m.to_dict(),
        "aa_floor": floor.to_dict() if floor else None,
        "regions": {k: v.to_dict() for k, v in regions.items()},
        "verdict": "PASS" if not reasons else "FAIL",
        "fail_reasons": reasons,
    }
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(f"A {args.a}\nB {args.b}  ({a.width}x{a.height})")
        print(f"pixel hash A {report['pixel_hash_a']}")
        print(f"pixel hash B {report['pixel_hash_b']}"
              f"{'  EXACT MATCH' if report['exact_pixel_match'] else ''}")
        print("A vs B: " + _fmt(m))
        if floor:
            print("A/A floor: " + _fmt(floor))
        worst = sorted(regions.items(), key=lambda kv: -kv[1].gt8_pct)[:5]
        for name, rm in worst:
            print(f"region {name}: " + _fmt(rm))
        if args.diff_out:
            print(f"diff image: {args.diff_out} (gain x{args.diff_gain})")
        print("IQ GATE: " + report["verdict"])
        for r in reasons:
            print(f"  FAIL: {r}")
    return 0 if not reasons else 1


def cmd_pair_dir(args) -> int:
    """Compare every A capture in a dir with its B (and AA) counterpart."""
    folder = Path(args.dir)
    if not folder.is_dir():
        raise ImageError(f"{folder} is not a directory")
    groups: dict[str, dict[str, Path]] = {}
    ignored = []
    for p in sorted(folder.iterdir()):
        if not p.is_file():
            continue
        parsed = parse_capture_name(p.name)
        if parsed is None:
            if p.suffix.lower() in {".png", ".pgm", ".ppm", ".bmp"}:
                raise ImageError(f"unrecognised capture: {p.name}")
            ignored.append(p.name)
            continue
        arms = groups.setdefault(parsed["key"], {})
        if parsed["arm"] in arms:
            raise ImageError(f"duplicate capture: {parsed['key']} arm {parsed['arm']}")
        arms[parsed["arm"]] = p
    if not groups:
        raise ImageError("no captures matching "
                         "<arm>__<route>__<marker>__<tier>__<seq>.png or "
                         "A-<marker>.png in that directory")
    gate = _gate_from_args(args)
    results, failures = [], 0
    for key in sorted(groups):
        arms = groups[key]
        if "A" not in arms or "B" not in arms:
            results.append({"key": key, "verdict": "INCOMPLETE",
                            "present": sorted(arms)})
            failures += 1
            continue
        a, b = read_image(arms["A"]), read_image(arms["B"])
        floor = (compare_images(a, read_image(arms["AA"]), args.threshold, include_alpha=args.include_alpha)
                 if "AA" in arms else None)
        m = compare_images(a, b, args.threshold, include_alpha=args.include_alpha)
        reasons = judge(m, floor, gate)
        if floor is None and not args.allow_no_aa:
            reasons.append("no AA capture: nondeterminism floor unknown "
                           "(--allow-no-aa to waive, recorded in report)")
        failures += bool(reasons)
        results.append({"key": key, "size": [a.width, a.height], "verdict": "PASS" if not reasons else "FAIL",
                        "exact_pixel_match": not m.high_precision and m.max_channel_diff == 0 and not m.alpha_max_diff,
                        "metrics": m.to_dict(),
                        "aa_floor": floor.to_dict() if floor else None,
                        "fail_reasons": reasons})
    report = {"schema": RECEIPT_SCHEMA, "policy": receipt_policy(gate, args), "kind": "pair-dir", "dir": str(folder), "pairs": results, "ignored": ignored,
              "verdict": "PASS" if failures == 0 else "FAIL"}
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        for r in results:
            if r["verdict"] == "INCOMPLETE":
                print(f"{r['key']}: INCOMPLETE (have {r['present']})")
            else:
                m = r["metrics"]
                print(f"{r['key']}: {r['verdict']}  >8/255={m['gt8_pct']:.4f}%"
                      f"  >1/255={m['gt1_pct']:.4f}%  max={m['max_channel_diff']}"
                      f"  lum={m['luminance_delta_pct']:+.3f}%"
                      f"{'  EXACT' if r['exact_pixel_match'] else ''}")
                for reason in r["fail_reasons"]:
                    print(f"  FAIL: {reason}")
        if ignored:
            print(f"ignored (not capture names): {', '.join(ignored)}")
        print("IQ GATE: " + report["verdict"])
    return 0 if failures == 0 else 1


def cmd_burst(args) -> int:
    """Compare the union of both inventories by route/marker/tier/sequence."""
    da, db = Path(args.dir_a), Path(args.dir_b)

    def inventory(folder, arm):
        found = {}
        for p in folder.iterdir():
            if not p.is_file():
                continue
            key = parse_capture_name(p.name)
            if key is None:
                if p.suffix.lower() in {".png", ".pgm", ".ppm", ".bmp"}:
                    raise ImageError(f"unrecognised burst capture: {p.name}")
                continue
            if key["arm"] != arm:
                raise ImageError(f"wrong capture arm in {folder}: {p.name}; expected {arm}")
            key = (f"{key['route']}__{key['marker']}__{key['tier']}__{key['seq']}"
                   if key['route'] else key['marker'])
            if key in found:
                raise ImageError(f"duplicate burst capture: {key}")
            found[key] = p
        return found

    left, right = inventory(da, "A"), inventory(db, "B")
    if not left and not right:
        raise ImageError("empty burst")
    gate = _gate_from_args(args)
    per_frame, failures = [], 0
    for name in sorted(left.keys() | right.keys()):
        if name not in left or name not in right:
            per_frame.append({"frame": name, "verdict":
                              "MISSING-IN-A" if name not in left else "MISSING-IN-B"})
            failures += 1
            continue
        a, b = read_image(left[name]), read_image(right[name])
        m = compare_images(a, b, args.threshold, include_alpha=args.include_alpha)
        reasons = judge(m, None, gate)
        failures += bool(reasons)
        per_frame.append({"frame": name, "size": [a.width, a.height],
                          "verdict": "PASS" if not reasons else "FAIL",
                          "metrics": m.to_dict(), "fail_reasons": reasons})
    ok = [f for f in per_frame if "metrics" in f]
    summary = {
        "frames": len(per_frame),
        "max_gt8_pct": max((f["metrics"]["gt8_pct"] for f in ok), default=None),
        "mean_gt8_pct": (sum(f["metrics"]["gt8_pct"] for f in ok) / len(ok)
                         if ok else None),
        "max_abs_luminance_delta_pct": max(
            (abs(float(f["metrics"]["luminance_delta_pct"])) for f in ok), default=None),
    }
    report = {"schema": RECEIPT_SCHEMA, "policy": receipt_policy(gate, args), "kind": "burst",
              "limitation": "Sampled capture parity, not proof against dropped or repeated "
                            "presents between captures; check title/present IDs and timing.",
              "dir_a": str(da), "dir_b": str(db), "summary": summary,
              "per_frame": per_frame,
              "verdict": "PASS" if failures == 0 else "FAIL"}
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(f"burst {da} vs {db}: {summary}")
        for f in per_frame:
            if f["verdict"] != "PASS":
                print(f"  {f['frame']}: {f['verdict']} {f.get('fail_reasons', '')}")
        print("IQ GATE: " + report["verdict"])
    return 0 if failures == 0 else 1


def cmd_name(args) -> int:
    print(capture_name(args.arm, args.route, args.marker, args.tier, args.seq))
    return 0


def cmd_manifest(args) -> int:
    if args.template:
        print(json.dumps(MANIFEST_TEMPLATE, indent=2))
        return 0
    try:
        obj = json.loads(Path(args.file).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as e:
        raise ImageError(f"cannot read manifest: {e}") from e
    problems = check_manifest(obj)
    if args.json:
        print(json.dumps({"file": args.file, "problems": problems,
                          "verdict": "PASS" if not problems else "FAIL"},
                         indent=2))
    elif problems:
        print(f"manifest {args.file}: FAIL (not evidence without these)")
        for p in problems:
            print(f"  - {p}")
    else:
        print(f"manifest {args.file}: PASS")
    return 0 if not problems else 1


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        prog="iq_gate.py",
        description="Screenshot IQ gate: pixel-diff A vs B against an A/A "
                    "floor. Fail = IQ tradeoff, regardless of fps.")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("compare", help="compare two captures")
    p.add_argument("a")
    p.add_argument("b")
    p.add_argument("--region", action="append",
                   help="name:x,y,w,h (repeatable; e.g. texture crop, HUD)")
    p.add_argument("--grid", help="also report per-cell metrics, e.g. 4x3")
    p.add_argument("--diff-out", help="write amplified diff as PPM")
    p.add_argument("--diff-gain", type=int, default=8)
    _add_gate_args(p)
    p.set_defaults(fn=cmd_compare)

    p = sub.add_parser("pair-dir", help="compare all A/B/AA captures in a dir")
    p.add_argument("dir")
    p.add_argument("--allow-no-aa", action="store_true")
    _add_gate_args(p)
    p.set_defaults(fn=cmd_pair_dir)

    p = sub.add_parser("burst", help="compare capture sequences across two directories by arm-independent marker/sequence")
    p.add_argument("dir_a")
    p.add_argument("dir_b")
    _add_gate_args(p)
    p.set_defaults(fn=cmd_burst)

    p = sub.add_parser("name", help="print a canonical capture filename")
    p.add_argument("--arm", required=True, choices=ARMS)
    p.add_argument("--route", required=True, choices=ROUTES)
    p.add_argument("--marker", required=True)
    p.add_argument("--tier", required=True, choices=TIERS)
    p.add_argument("--seq", type=int, default=1)
    p.set_defaults(fn=cmd_name)

    p = sub.add_parser("manifest", help="validate a capture manifest JSON")
    p.add_argument("file", nargs="?")
    p.add_argument("--template", action="store_true")
    p.add_argument("--json", action="store_true")
    p.set_defaults(fn=cmd_manifest)

    args = ap.parse_args(argv)
    if args.cmd == "manifest" and not args.template and not args.file:
        ap.error("manifest needs a file or --template")
    try:
        return args.fn(args)
    except ImageError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
