#!/usr/bin/env python3
"""Turn a LumeGX/Larp release log into an fps / lows / VRAM report.

Python 3.9+ standard library only.  Reads, read-only:

* a release ``play.log`` (ANSI colours and UTF-16 tolerated), or
* a log-bundle ``.zip`` (the ``logs/play.log`` member is used), and
* optionally a raw per-frame ``LARP_STUTTER=<file>`` TSV (``s ms ...``)
  or explicitly labelled ``title_frame_ms`` intervals. Native ``LARP_DIAG_CSV``
  requires its corresponding play.log with sample=1. Generic/shown clocks
  cannot establish title FPS. Use one raw capture per report.

Honesty rules (see the A/B checklist this tool serves):

* Title frames and shown/generated pictures are different clocks and are
  never pooled.  Frame-generation pacing is reported separately.
* A release log only carries ~5 s window aggregates.  Window percentiles
  are never averaged into a pooled percentile, and no 1% / 0.1% low is
  invented from them: without raw per-frame times those are reported as
  not computable, with the capture that would make them computable.
* With raw frame times, percentiles are nearest-rank
  ``t_(ceil(share * n))`` and the 1% / 0.1% low is the inverted mean of
  the slowest ``k = ceil(0.01n)`` / ``ceil(0.001n)`` frames.  Every tail
  number prints its ``n`` and ``k``; ``k < 30`` is SCREENING, not a claim.
* Mean fps is ``n / sum(t)``, never the mean of ``1000/t``.
* Output is anonymised by default: no user names, home paths, host names,
  GUIDs or pointer addresses are echoed, and input files are named only by
  a redacted basename.  ``--no-anonymise`` exists for purely local use.
* A faster number bought by dropped work, a quality cut, or a lower
  render size is flagged, not celebrated: dropped indirect executions,
  streamed-texture levels below the title's choice, LOD put-backs and
  the upscaler render/output sizes are part of the report.
"""

import argparse
import csv
import io
import json
import math
import re
import sys
import zipfile
from datetime import datetime
from pathlib import Path
from statistics import median

ANSI = re.compile(r"\x1b\[[0-9;]*m")
STAMP = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z")

FPS = re.compile(
    r"([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) ms preparing: copies [\d.]+ ms [\d.]+ MB; "
    r"([\d.]+) ms on the GPU; [\d.]+ ms copying back [\d.]+ MB\), (\d+) draws/frame; "
    r"dropped per frame: (\d+) without a host pipeline \((\d+) being made\), "
    r"(\d+) indirect executions")
# Older / partial fps lines: keep fps, ms, draws and the dropped counts.
FPS_LOOSE = re.compile(
    r"([\d.]+) fps, ([\d.]+) ms/frame .*?(\d+) draws/frame; dropped per frame: "
    r"(\d+) without a host pipeline \((\d+) being made\), (\d+) indirect executions")
PRESENT = re.compile(
    r"times between (?:title )?presents over (\d+) (?:frames|intervals(?: \([^)]*\))?): shortest ([\d.]+) ms, median ([\d.]+), "
    r"95th percentile ([\d.]+), 99th ([\d.]+), longest ([\d.]+); change from one to the "
    r"next: median ([\d.]+) ms, 95th percentile ([\d.]+), largest ([\d.]+); (\d+) over 50 ms")
CARD = re.compile(
    r"card memory(?:, as its use passes the budget)?: the card's own (\d+) MB in use of a "
    r"budget of (\d+) MB(?: \((\d+) MB of it reserved for the process\))?; the PC's shared "
    r"with the card (\d+) MB in use; the layer's account on the card (\d+) MB, largest: ([^;]+);")
CARD_FULL = re.compile(
    r"card memory: full, (\d+) MB in use of a budget of (\d+) MB for (\d+) s")
CARD_STALL = re.compile(
    r"card memory: the card stalls near its budget, (\d+) MB in use of (\d+) MB with the "
    r"layer waiting on it (\d+) ms of the last second, for (\d+) s")
STREAM_LEVELS = re.compile(r"card memory: streamed textures (\d+) levels? below the title's choice")
SHOWN = re.compile(
    r"frame generation: (?:pictures shown|shown pictures \(generated and the title's own, not title fps\)) "
    r"([\d.]+) a second; between them shortest ([\d.]+) ms, "
    r"median ([\d.]+), 95th percentile ([\d.]+), longest ([\d.]+); (\d+) of (\d+) under 8 ms"
    r"(?: \([\d.]+%\))?, (\d+) over 25 ms(?: \([\d.]+%\), \d+ pauses of 250 ms or more left out)?; "
    r"(\d+) of the title's own shown late, (?:(\d+) title pictures let go(?: in catch-up)?; )?"
    r"(\d+) generated let go")
FG_ON = re.compile(r"(MVFG|FSR|DLSS) frame generation: on(?:, (\d+) generated to each frame of the title \((\d+)x\))?")
ADAPTER = re.compile(r"selected high-performance adapter adapter=(.+?) vendor=(0x[0-9a-fA-F]+) vram_mb=(\d+)")
SWAPCHAIN = re.compile(r"swap chain: presenting to a window width=(\d+) height=(\d+)")
UPSCALER = re.compile(r"upscaler: the title made its .*? context upscaler=\"([^\"]+)\" .*?max_render=(\d+x\d+) max_upscale=(\d+x\d+)")
DLSS_FEATURE = re.compile(r"DLSS: feature made render=(\d+x\d+) output=(\d+x\d+)")
WAITS = re.compile(
    r"pipelines: waits of draws and dispatches in play since the last line waits=(\d+) "
    r"made_here=(\d+) total_ms=([\d.]+) longest_ms=([\d.]+) of_4_ms_or_more=(\d+)")
QUEUED = re.compile(r"pipelines: those of the title's creations in earlier runs are queued listed=(\d+) queued=(\d+)")
HOLD = re.compile(r"still_made_in_the_background=(\d+)")
DESCRIPTOR = re.compile(
    r"descriptor tables bound by offset \(LARP_TABLE_DIRECT\), per frame: (\d+) binds .*?; "
    r"lists published (\d+), again (\d+)")
AUDIO = re.compile(r"dry blocks (\d+); opus")
LOD = re.compile(r"settings: object detail distance put back to ([\d.]+) \(the title's LOD start-up stored ([\d.]+)\)")

# ---------------------------------------------------------------- anonymise

_ANON_SUBS = [
    (re.compile(r"[A-Za-z]:\\[^\s\"']*"), "<path>"),                     # C:\Users\...
    (re.compile(r"\\\\[^\s\"']+"), "<path>"),                            # UNC
    (re.compile(r"/(?:home|Users|root)/[^\s\"':]+"), "<path>"),          # /home/...
    (re.compile(r"(?i)\b(?:user(?:name)?|host(?:name)?|computer(?:name)?)[=:\s]+[^\s,;\"']+"),
     "<redacted>"),
    (re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"),
     "<guid>"),
    (re.compile(r"\bdata/[0-9A-Fa-f]{6,}\b"), "data/<id>"),
    (re.compile(r"\b0x[0-9a-fA-F]{7,}\b"), "<addr>"),                    # pointers, not vendor ids
    (re.compile(r"[\w.+-]+@[\w-]+\.[\w.]+"), "<email>"),
]


def anonymise(text):
    """Strip user names, paths, host names, GUIDs and addresses from text."""
    out = str(text)
    for pattern, replacement in _ANON_SUBS:
        out = pattern.sub(replacement, out)
    return out


def display_name(path, anonymised=True):
    name = Path(path).name
    if not anonymised:
        return str(path)
    # Bundle names embed a per-user/system hash and a timestamp; keep only
    # the shape, e.g. lumegx-<id>-<date>.zip / play.log.
    name = re.sub(r"-[0-9a-f]{6,}-", "-<id>-", name)
    name = re.sub(r"-\d{10,}", "-<ts>", name)
    if name in ("play.log", "stutter.tsv") or re.fullmatch(r"lumegx-<id>-\d{4}-\d\d-\d\d-<ts>\.zip", name):
        return name
    return "input" + (Path(name).suffix.lower() if Path(name).suffix.lower() in {".zip", ".csv", ".tsv", ".log"} else "")


# ---------------------------------------------------------------- statistics

def nearest_rank(sorted_values, share):
    """t_(ceil(share * n)) of an ascending list; share in (0, 1]."""
    if not sorted_values:
        return None
    rank = max(1, math.ceil(share * len(sorted_values)))
    return sorted_values[min(rank, len(sorted_values)) - 1]


def tail_grade(k):
    """Sample-count grade for a tail resting on k frames (A/B checklist §3)."""
    if k >= 100:
        return "strong"
    if k >= 30:
        return "claim-grade minimum"
    if k >= 10:
        return "SCREENING (CV~32%)"
    return "SCREENING (very thin)"


def frame_stats(times_ms):
    """Exact pooled title-frame statistics from raw intervals in ms."""
    times = [t for t in times_ms if t is not None and math.isfinite(t) and t > 0]
    if not times:
        return None
    ordered = sorted(times)
    n = len(times)
    med = nearest_rank(ordered, 0.50)
    steps = sorted(abs(b - a) for a, b in zip(times, times[1:]))
    stats = {
        "n": n,
        "mean_fps": n / (sum(times) / 1000.0),
        "mean_ms": sum(times) / n,
        "median_ms": med,
        "p95_ms": nearest_rank(ordered, 0.95),
        "p99_ms": nearest_rank(ordered, 0.99),
        "p999_ms": nearest_rank(ordered, 0.999),
        "longest_ms": ordered[-1],
        "shortest_ms": ordered[0],
        "over_50ms": sum(1 for t in times if t > 50.0),
        "over_2x_median": sum(1 for t in times if med and t > 2 * med),
        "step_median_ms": nearest_rank(steps, 0.50) if steps else None,
        "step_p95_ms": nearest_rank(steps, 0.95) if steps else None,
    }
    for label, share in (("low_1pct", 0.01), ("low_01pct", 0.001)):
        k = max(1, math.ceil(share * n))
        slowest = ordered[-k:]
        stats[label] = {
            "fps": 1000.0 / (sum(slowest) / k),
            "k": k,
            "grade": tail_grade(k),
        }
    stats["p99_k"] = max(1, math.ceil(0.01 * n))
    stats["p999_k"] = max(1, math.ceil(0.001 * n))
    stats["p95_k"] = max(1, math.ceil(0.05 * n))
    return stats


def _median_or_none(values):
    values = [v for v in values if v is not None]
    return median(values) if values else None


# ---------------------------------------------------------------- parsing

def _stamp(line):
    m = STAMP.search(line)
    if not m:
        return None
    try:
        return datetime.fromisoformat(m[1])
    except ValueError:
        return None


def parse_log(lines):
    """Parse release-log lines into windows, memory samples and context."""
    log = {
        "windows": [], "card": [], "shown": [], "waits": [], "descriptor": [],
        "full_events": [], "stall_events": [], "context": {}, "audio_dry": [],
        "queued_listed": None, "still_background": None, "lines": 0, "diag_csv": [],
    }
    pending_present = None
    for raw in lines:
        line = ANSI.sub("", raw).strip()
        if not line:
            continue
        log["lines"] += 1
        at = _stamp(line)
        ctx = log["context"]
        if "diag: per-frame CSV on (LARP_DIAG_CSV)" in line:
            path = re.search(r'\bpath=(?:"([^"]+)"|(\S+))', line)
            sample = re.search(r"\bsample=(\d+)\b", line)
            if path and sample:
                # Compare only the basename; never serialize the private path.
                name = (path[1] or path[2]).replace("\\", "/").rsplit("/", 1)[-1]
                log["diag_csv"].append((name.casefold(), int(sample[1])))
        if m := PRESENT.search(line):
            pending_present = {
                "frames": int(m[1]), "shortest": float(m[2]), "median": float(m[3]),
                "p95": float(m[4]), "p99": float(m[5]), "longest": float(m[6]),
                "step_median": float(m[7]), "step_p95": float(m[8]),
                "step_largest": float(m[9]), "over_50": int(m[10]), "at": at,
            }
            continue
        if m := FPS.search(line):
            window = {
                "fps": float(m[1]), "ms": float(m[2]), "preparing_ms": float(m[3]),
                "gpu_ms": float(m[4]), "draws": int(m[5]),
                "dropped_no_pipeline": int(m[6]), "being_made": int(m[7]),
                "dropped_indirect": int(m[8]), "at": at, "present": pending_present,
            }
            pending_present = None
            log["windows"].append(window)
            continue
        if m := FPS_LOOSE.search(line):
            window = {
                "fps": float(m[1]), "ms": float(m[2]), "preparing_ms": None,
                "gpu_ms": None, "draws": int(m[3]),
                "dropped_no_pipeline": int(m[4]), "being_made": int(m[5]),
                "dropped_indirect": int(m[6]), "at": at, "present": pending_present,
            }
            pending_present = None
            log["windows"].append(window)
            continue
        if m := CARD.search(line):
            pools = []
            pending = ""
            for part in m[6].split(", "):  # pool names may contain ", "
                part = f"{pending}, {part}" if pending else part
                name, _, size = part.rpartition(" ")
                if size.isdigit():
                    pools.append((name.strip(), int(size)))
                    pending = ""
                else:
                    pending = part
            log["card"].append({
                "used": int(m[1]), "budget": int(m[2]),
                "reserved": int(m[3]) if m[3] else None,
                "shared": int(m[4]), "layer": int(m[5]), "pools": pools, "at": at,
            })
            continue
        if m := CARD_FULL.search(line):
            log["full_events"].append({"used": int(m[1]), "budget": int(m[2]),
                                       "seconds": int(m[3]), "at": at})
            continue
        if m := CARD_STALL.search(line):
            log["stall_events"].append({"used": int(m[1]), "budget": int(m[2]),
                                        "waited_ms": int(m[3]), "seconds": int(m[4]),
                                        "at": at})
            continue
        if m := SHOWN.search(line):
            log["shown"].append({
                "per_second": float(m[1]), "shortest": float(m[2]),
                "median": float(m[3]), "p95": float(m[4]), "longest": float(m[5]),
                "under_8": int(m[6]), "of": int(m[7]), "over_25": int(m[8]),
                "late": int(m[9]), "title_dropped": int(m[10]) if m[10] else None, "let_go": int(m[11]), "at": at,
            })
            continue
        if m := WAITS.search(line):
            log["waits"].append({"waits": int(m[1]), "made_here": int(m[2]),
                                 "total_ms": float(m[3]), "longest_ms": float(m[4]),
                                 "of_4ms_or_more": int(m[5]), "at": at})
            continue
        if m := DESCRIPTOR.search(line):
            log["descriptor"].append({"binds": int(m[1]), "published": int(m[2]),
                                      "again": int(m[3]), "at": at})
            continue
        if m := AUDIO.search(line):
            log["audio_dry"].append(int(m[1]))
        if m := STREAM_LEVELS.search(line):
            ctx["stream_levels_below"] = max(ctx.get("stream_levels_below", 0), int(m[1]))
        if m := ADAPTER.search(line):
            ctx["adapter"] = m[1].strip()
            ctx["vram_mb"] = int(m[3])
        if m := SWAPCHAIN.search(line):
            ctx["swapchain"] = f"{m[1]}x{m[2]}"
        if m := UPSCALER.search(line):
            ctx["upscaler"] = m[1]
            ctx["render_size"] = m[2]
            ctx["upscale_size"] = m[3]
        if m := DLSS_FEATURE.search(line):
            ctx.setdefault("upscaler", "DLSS")
            ctx["render_size"] = m[1]
            ctx["upscale_size"] = m[2]
        if m := FG_ON.search(line):
            ctx["frame_generation"] = m[1] + (f" {m[3]}x" if m[3] else "")
        if m := QUEUED.search(line):
            log["queued_listed"] = int(m[2])
        if m := HOLD.search(line):
            log["still_background"] = int(m[1])
        if m := LOD.search(line):
            ctx["lod_put_back"] = (float(m[1]), float(m[2]))
    return log


NATIVE_DIAG = ("frame", "t_us", "interval_us", "draws", "dropped_no_host",
               "dropped_indirect", "gen_shown", "queue_waiting", "making_now")


def raw_header(text):
    first = text.lstrip().splitlines()[0] if text.strip() else ""
    delim = "\t" if "\t" in first else ","
    return tuple(c.strip().lower() for c in next(csv.reader([first], delimiter=delim))), delim


def parse_frames(text, *, verified_native=False):
    """Return title-present intervals, never inferred from a generic time column."""
    header, delim = raw_header(text)
    if len(header) != len(set(header)):
        raise ValueError("duplicate frame columns")
    if header == NATIVE_DIAG:
        if not verified_native:
            raise ValueError("native CSV needs its matching play.log capture banner with sample=1")
        column, divisor = "interval_us", 1000
    elif header[:5] == ("s", "ms", "median_ms", "late", "draws") and delim == "\t":
        column, divisor = "ms", 1
    elif "title_frame_ms" in header:
        column, divisor = "title_frame_ms", 1
    else:
        return []
    col = header.index(column)
    out = []
    rows = csv.reader(io.StringIO(text.strip()), delimiter=delim)
    next(rows, None)
    for i, row in enumerate(rows, 2):
        if not row:
            continue
        try:
            value = float(row[col]) / divisor
        except (ValueError, IndexError):
            raise ValueError(f"invalid title interval at row {i}") from None
        if value == 0 and i == 2 and header == NATIVE_DIAG:
            continue  # Native first present has no predecessor.
        if not math.isfinite(value) or value <= 0:
            raise ValueError(f"invalid title interval at row {i}")
        out.append(value)  # A 5+s gameplay stall is not automatically a load.
    return out


def read_input(path):
    """Return (kind, text): kind is 'log', 'frames'; zip bundles unwrapped."""
    path = Path(path)
    if path.suffix.lower() == ".zip":
        with zipfile.ZipFile(path) as bundle:
            names = bundle.namelist()
            member = next((n for n in names if n.endswith("logs/play.log")), None) or \
                next((n for n in names if n.endswith("play.log")), None)
            if member is None:
                raise ValueError("zip has no play.log member")
            data = bundle.read(member)
        return "log", _decode(data)
    data = path.read_bytes()
    text = _decode(data)
    first = text.lstrip().splitlines()[0] if text.strip() else ""
    if path.suffix.lower() in {".csv", ".tsv"} or first.startswith("s\tms") or "title_frame_ms" in raw_header(text)[0]:
        return "frames", text
    return "log", text


def _decode(data):
    if data[:2] in (b"\xff\xfe", b"\xfe\xff"):
        return data.decode("utf-16", errors="replace")
    return data.decode("utf-8-sig", errors="replace")


# ---------------------------------------------------------------- summarise

def summarise(log, frame_times=None, min_draws=100):
    """Build the report dict.  Gameplay windows: draws/frame >= min_draws."""
    windows = log["windows"]
    gameplay = [w for w in windows if w["draws"] >= min_draws]
    excluded = len(windows) - len(gameplay)
    report = {"context": dict(log["context"]), "warnings": []}
    warn = report["warnings"].append

    # --- title windows (screening grade: aggregates, never pooled) ---
    present = [w["present"] for w in gameplay if w["present"]]
    frames = sum(p["frames"] for p in present)
    title = {
        "windows": len(gameplay), "windows_total": len(windows),
        "windows_excluded_low_draws": excluded, "min_draws": min_draws,
        "frames_in_present_windows": frames,
        "window_fps_median": _median_or_none([w["fps"] for w in gameplay]),
        "window_fps_min": min((w["fps"] for w in gameplay), default=None),
        "window_fps_max": max((w["fps"] for w in gameplay), default=None),
        "draws_median": _median_or_none([w["draws"] for w in gameplay]),
        "preparing_ms_median": _median_or_none([w["preparing_ms"] for w in gameplay]),
        "gpu_ms_median": _median_or_none([w["gpu_ms"] for w in gameplay]),
    }
    if present:
        over50 = sum(p["over_50"] for p in present)
        title.update({
            "window_median_ms_median": median([p["median"] for p in present]),
            "window_median_ms_worst": max(p["median"] for p in present),
            "window_p95_ms_median": median([p["p95"] for p in present]),
            "window_p95_ms_worst": max(p["p95"] for p in present),
            "window_p99_ms_median": median([p["p99"] for p in present]),
            "window_p99_ms_worst": max(p["p99"] for p in present),
            "longest_ms": max(p["longest"] for p in present),
            "over_50ms": over50,
            "over_50ms_share": over50 / frames if frames else None,
            "step_median_ms_median": median([p["step_median"] for p in present]),
            "step_p95_ms_median": median([p["step_p95"] for p in present]),
        })
    report["title_windows"] = title
    if not windows:
        warn("no fps windows found: is this a release play.log?")
    if excluded:
        warn(f"{excluded} low-draw window(s) (<{min_draws} draws/frame: menu/load) "
             "excluded from headline windows; use --min-draws 0 to include them")
    if title["gpu_ms_median"] is not None and title["gpu_ms_median"] < 0.05:
        warn("'ms on the GPU' ~0 is sync wait, not GPU work: CPU-bound vs GPU-bound "
             "cannot be split from this log")

    # --- exact lows only from raw frame times ---
    exact = frame_stats(frame_times) if frame_times else None
    report["title_exact"] = exact
    if exact:
        for label, key in (("p99 / 1% low", "low_1pct"), ("p99.9 / 0.1% low", "low_01pct")):
            low = exact[key]
            if low["k"] < 30:
                warn(f"{label} rests on k={low['k']} tail frames (n={exact['n']}): "
                     f"{low['grade']} -- pool repeats to k>=30 before claiming")
    elif windows:
        warn("1% / 0.1% lows NOT computable from window aggregates (never average "
             "window percentiles); capture unsampled title frames with LARP_DIAG_CSV and "
             "pass the CSV with its play.log for recorded title lows")

    # --- dropped work ---
    def weighted(key):
        pairs = [(w[key], w["present"]["frames"]) for w in gameplay if w["present"]]
        if pairs and sum(n for _, n in pairs):
            return sum(v * n for v, n in pairs) / sum(n for _, n in pairs)
        return _median_or_none([w[key] for w in gameplay])

    report["dropped"] = {
        "indirect_per_frame_weighted": weighted("dropped_indirect"),
        "indirect_per_frame_median": _median_or_none(
            [w["dropped_indirect"] for w in gameplay]),
        "indirect_per_frame_max": max((w["dropped_indirect"] for w in gameplay),
                                      default=None),
        "no_pipeline_per_frame_weighted": weighted("dropped_no_pipeline"),
        "no_pipeline_per_frame_max": max((w["dropped_no_pipeline"] for w in gameplay),
                                         default=None),
    }
    ind = report["dropped"]["indirect_per_frame_weighted"]
    if report["dropped"]["no_pipeline_per_frame_weighted"]:
        warn("draws without a host pipeline were dropped; faster is not proof of equal output")
    if ind:
        warn(f"dropped indirect executions ~{ind:.0f}/frame: work is being left out, "
             "so fps is not a like-for-like render of the full scene")

    # --- pipeline queue (being-made is the release log's queue proxy) ---
    queue = [w["being_made"] for w in windows]
    waits = log["waits"]
    report["pipeline"] = {
        "being_made_first": queue[0] if queue else None,
        "being_made_peak": max(queue) if queue else None,
        "being_made_last": queue[-1] if queue else None,
        "drained": (queue[-1] == 0) if queue else None,
        "queued_at_start": log["queued_listed"],
        "still_background_at_hold_end": log["still_background"],
        "waits_total": sum(w["waits"] for w in waits) if waits else None,
        "waits_longest_ms": max((w["longest_ms"] for w in waits), default=None),
        "waits_of_4ms_or_more": sum(w["of_4ms_or_more"] for w in waits) if waits else None,
    }
    if queue and queue[-1] > 0:
        warn(f"pipeline queue not drained at log end ({queue[-1]} still being made): "
             "cold-compile cost is inside these frame times")

    # --- VRAM budget / paging ---
    card = log["card"]
    if card:
        known = [c for c in card if c["budget"] > 0]
        over = [c for c in known if c["used"] > c["budget"]]
        # Approximate time over budget from sample timestamps (cadence ~10 s).
        over_seconds = 0.0
        for a, b in zip(card, card[1:]):
            if a["used"] > a["budget"] > 0 and a["at"] and b["at"]:
                over_seconds += max(0.0, (b["at"] - a["at"]).total_seconds())
        peak = max(known, key=lambda c: c["used"] / c["budget"], default=None)
        last = card[-1]
        report["vram"] = {
            "samples": len(card), "known_budget_samples": len(known),
            "budget_mb_first": card[0]["budget"], "budget_mb_last": last["budget"],
            "budget_mb_min": min(c["budget"] for c in card),
            "used_mb_peak": max(c["used"] for c in card),
            "used_mb_last": last["used"],
            "peak_pct_of_budget": 100.0 * peak["used"] / peak["budget"] if peak else None,
            "over_budget_samples": len(over),
            "over_budget_share": len(over) / len(known) if known else None,
            "over_budget_max_mb": max((c["used"] - c["budget"] for c in over), default=0),
            "approx_seconds_over_budget": round(over_seconds, 1),
            "shared_mb_peak": max(c["shared"] for c in card),
            "shared_mb_median": median([c["shared"] for c in card]),
            "shared_mb_last": last["shared"],
            "layer_mb_last": last["layer"],
            "reserved_mb": last["reserved"],
            "largest_pools_last": last["pools"],
            "full_events": len(log["full_events"]),
            "full_event_max_seconds": max((e["seconds"] for e in log["full_events"]),
                                          default=None),
            "stall_events": len(log["stall_events"]),
        }
        v = report["vram"]
        if over:
            warn(f"VRAM over budget in {len(over)}/{len(known)} known-budget samples "
                 f"(peak {v['peak_pct_of_budget']:.0f}% of budget, "
                 f"+{v['over_budget_max_mb']} MB): memory pressure is possible, "
                 "but neither eviction nor its frame-time cost was measured")
        if log["full_events"] or log["stall_events"]:
            warn("indirect paging evidence (pressure, not measured evictions): "
                 f"{len(log['full_events'])} 'card memory: full' and "
                 f"{len(log['stall_events'])} stall-near-budget event(s)")
    else:
        report["vram"] = None
        warn("no card-memory samples in log: VRAM budget/paging unknown")

    # --- shown/generated pictures (separate clock, pacing only) ---
    shown = log["shown"]
    if shown:
        total = sum(s["of"] for s in shown)
        report["shown"] = {
            "windows": len(shown), "pictures": total,
            "per_second_median": median([s["per_second"] for s in shown]),
            "interval_median_ms_median": median([s["median"] for s in shown]),
            "interval_p95_ms_median": median([s["p95"] for s in shown]),
            "under_8ms_share": sum(s["under_8"] for s in shown) / total if total else None,
            "over_25ms_share": sum(s["over_25"] for s in shown) / total if total else None,
            "late_total": sum(s["late"] for s in shown),
            "title_dropped": (sum(s["title_dropped"] for s in shown)
                              if all(s["title_dropped"] is not None for s in shown) else None),
            "let_go_total": sum(s["let_go"] for s in shown),
        }
    else:
        report["shown"] = None

    # --- descriptor / audio covariates ---
    desc = [d for d in log["descriptor"] if d["binds"] > 0]
    report["descriptor"] = {
        "binds_per_frame_median": _median_or_none([d["binds"] for d in desc]),
        "published_per_frame_median": _median_or_none([d["published"] for d in desc]),
    } if desc else None
    report["audio_dry_blocks_windows_sum"] = sum(log["audio_dry"]) if log["audio_dry"] else None

    ctx = report["context"]
    if ctx.get("stream_levels_below"):
        warn(f"streamed textures {ctx['stream_levels_below']} level(s) below the "
             "title's choice: a quality cut is already in this run")
    if ctx.get("lod_put_back"):
        warn(f"object detail distance put back to {ctx['lod_put_back'][0]} "
             f"(title stored {ctx['lod_put_back'][1]}): verify the intended LOD for an image-quality comparison")
    return report


# ---------------------------------------------------------------- rendering

def _fmt(value, spec="{:.1f}", suffix=""):
    return "n/a" if value is None else spec.format(value) + suffix


def render(report, source_name):
    ctx, t = report["context"], report["title_windows"]
    out = [f"LumeGX log report: {source_name}", "=" * 60]
    bits = []
    if ctx.get("adapter"):
        bits.append(ctx["adapter"] + (f" ({ctx['vram_mb']} MB)" if ctx.get("vram_mb") else ""))
    if ctx.get("swapchain"):
        bits.append(f"swapchain {ctx['swapchain']}")
    if ctx.get("upscaler"):
        bits.append(f"{ctx['upscaler']} render {ctx.get('render_size', '?')} -> "
                    f"{ctx.get('upscale_size', '?')}")
    if ctx.get("frame_generation"):
        bits.append(f"FG {ctx['frame_generation']}")
    if bits:
        out.append("Context: " + "; ".join(bits))

    out += ["", "Title frames (window aggregates, SCREENING grade -- not pooled)"]
    out.append(f"  windows: {t['windows']} gameplay of {t['windows_total']} "
               f"({t['windows_excluded_low_draws']} low-draw excluded), "
               f"{t['frames_in_present_windows']} frames in present windows")
    out.append(f"  window fps: median {_fmt(t['window_fps_median'])} "
               f"(range {_fmt(t['window_fps_min'])}-{_fmt(t['window_fps_max'])}), "
               f"draws/frame median {_fmt(t['draws_median'], '{:.0f}')}")
    if "window_median_ms_median" in t:
        out.append(f"  present interval, median of window medians: "
                   f"{t['window_median_ms_median']:.1f} ms "
                   f"(worst window {t['window_median_ms_worst']:.1f} ms)")
        out.append(f"  present interval, median of window p95/p99: "
                   f"{t['window_p95_ms_median']:.1f} / {t['window_p99_ms_median']:.1f} ms "
                   f"(worst window p99 {t['window_p99_ms_worst']:.1f} ms)")
        out.append(f"  longest frame {t['longest_ms']:.1f} ms; "
                   f">50 ms: {t['over_50ms']} ({100 * (t['over_50ms_share'] or 0):.1f}% pooled count); "
                   f"|step| median-of-medians {t['step_median_ms_median']:.1f} ms, "
                   f"p95 {t['step_p95_ms_median']:.1f} ms")
    out.append(f"  preparing median {_fmt(t['preparing_ms_median'], suffix=' ms/frame')}; "
               f"'on the GPU' median {_fmt(t['gpu_ms_median'], suffix=' ms (sync wait)')}")

    exact = report["title_exact"]
    out += ["", "Title lows (exact, pooled raw frame times)"]
    if exact:
        out.append(f"  n={exact['n']} frames; mean fps {exact['mean_fps']:.1f} "
                   f"(n/sum t); median {exact['median_ms']:.1f} ms, "
                   f"p95 {exact['p95_ms']:.1f} ms (k={exact['p95_k']}), "
                   f"p99 {exact['p99_ms']:.1f} ms (k={exact['p99_k']}), "
                   f"p99.9 {exact['p999_ms']:.1f} ms (k={exact['p999_k']})")
        for label, key, pct in (("1% low", "low_1pct", exact["p99_ms"]),
                                ("0.1% low", "low_01pct", exact["p999_ms"])):
            low = exact[key]
            out.append(f"  {label}: {low['fps']:.1f} fps (inverted mean of slowest "
                       f"k={low['k']}, {low['grade']}); 1000/pct = {1000.0 / pct:.1f} fps")
        out.append(f"  longest {exact['longest_ms']:.1f} ms; >50 ms "
                   f"{exact['over_50ms']} ({100 * exact['over_50ms'] / exact['n']:.1f}%); "
                   f">2x median {exact['over_2x_median']}; |step| median "
                   f"{_fmt(exact['step_median_ms'], suffix=' ms')}, p95 "
                   f"{_fmt(exact['step_p95_ms'], suffix=' ms')}")
    else:
        out.append("  not computable from this log alone (window aggregates only);")
        out.append("  capture LARP_DIAG_CSV with LARP_DIAG_SAMPLE=1 and pass the matching play.log.")

    d, p = report["dropped"], report["pipeline"]
    out += ["", "Dropped work and pipeline queue"]
    out.append(f"  dropped indirect: {_fmt(d['indirect_per_frame_weighted'], '{:.0f}')}/frame "
               f"frame-weighted (median {_fmt(d['indirect_per_frame_median'], '{:.0f}')}, "
               f"max {_fmt(d['indirect_per_frame_max'], '{:.0f}')}); "
               f"no-pipeline {_fmt(d['no_pipeline_per_frame_weighted'], '{:.1f}')}/frame "
               f"(max {_fmt(d['no_pipeline_per_frame_max'], '{:.0f}')})")
    out.append(f"  pipelines being made: first {_fmt(p['being_made_first'], '{:.0f}')}, "
               f"peak {_fmt(p['being_made_peak'], '{:.0f}')}, "
               f"last {_fmt(p['being_made_last'], '{:.0f}')} "
               f"({'unknown' if p['drained'] is None else 'drained' if p['drained'] else 'NOT drained'}); "
               f"queued at start {_fmt(p['queued_at_start'], '{:.0f}')}, "
               f"still background at hold end {_fmt(p['still_background_at_hold_end'], '{:.0f}')}")
    if p["waits_total"] is not None:
        out.append(f"  in-play pipeline waits: {p['waits_total']} total, longest "
                   f"{p['waits_longest_ms']:.1f} ms, {p['waits_of_4ms_or_more']} of >=4 ms")

    v = report["vram"]
    out += ["", "VRAM budget and paging"]
    if v:
        out.append(f"  samples {v['samples']}; budget {v['budget_mb_first']} -> "
                   f"{v['budget_mb_last']} MB (min {v['budget_mb_min']}); "
                   f"used peak {v['used_mb_peak']} MB; highest budget use {_fmt(v['peak_pct_of_budget'], '{:.0f}', '%')} of "
                   f"budget, last {v['used_mb_last']} MB; reserved "
                   f"{_fmt(v['reserved_mb'], '{:.0f}', ' MB')}")
        out.append(f"  over budget: {v['over_budget_samples']}/{v['known_budget_samples']} known-budget samples "
                   f"({_fmt(v['over_budget_share'], '{:.0%}')}), max +{v['over_budget_max_mb']} MB, "
                   f"~{v['approx_seconds_over_budget']:.0f} s by sample timestamps; "
                   f"full events {v['full_events']}, stall events {v['stall_events']}")
        out.append(f"  shared memory (not an eviction count): peak {v['shared_mb_peak']} MB, median "
                   f"{v['shared_mb_median']:.0f} MB, last {v['shared_mb_last']} MB; "
                   f"layer account last {v['layer_mb_last']} MB")
        if v["largest_pools_last"]:
            out.append("  largest pools (last): " + ", ".join(
                f"{name} {size}" for name, size in v["largest_pools_last"]))
    else:
        out.append("  no card-memory samples in log")

    s = report["shown"]
    if s:
        out += ["", "Shown/generated pictures (pacing only, never title fps)"]
        out.append(f"  {s['pictures']} timed intervals in {s['windows']} windows; "
                   f"shown/s median {s['per_second_median']:.1f}; interval "
                   f"median-of-medians {s['interval_median_ms_median']:.1f} ms, "
                   f"p95 {s['interval_p95_ms_median']:.1f} ms; "
                   f"<8 ms {100 * (s['under_8ms_share'] or 0):.1f}%, "
                   f">25 ms {100 * (s['over_25ms_share'] or 0):.1f}% (pooled counts); "
                   f"late {s['late_total']}, generated let go {s['let_go_total']}, title let go {_fmt(s['title_dropped'], '{:.0f}')}")
    if report["descriptor"]:
        desc = report["descriptor"]
        out.append(f"\nDescriptor tables (all windows): binds/frame median "
                   f"{desc['binds_per_frame_median']:.0f}, lists published/frame "
                   f"median {desc['published_per_frame_median']:.0f}")
    if report["audio_dry_blocks_windows_sum"] is not None:
        out.append(f"Audio dry blocks (sum over windows): "
                   f"{report['audio_dry_blocks_windows_sum']}")
    if report["warnings"]:
        out += ["", "Warnings"]
        out += [f"  ! {w}" for w in report["warnings"]]
    return "\n".join(out) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="fps / lows / VRAM report from a LumeGX release log "
                    "(play.log, log-bundle .zip, plus optional LARP_STUTTER TSV).")
    parser.add_argument("inputs", nargs="+",
                        help="play.log / bundle.zip [frames.tsv ...]")
    parser.add_argument("--frames", help="raw per-frame TSV/CSV (LARP_STUTTER output)")
    parser.add_argument("--min-draws", type=int, default=100,
                        help="gameplay window threshold, draws/frame (default 100; "
                             "0 includes menu/load windows)")
    parser.add_argument("--json", action="store_true", help="emit JSON instead of text")
    parser.add_argument("--no-anonymise", action="store_true",
                        help="echo full input paths (local use only)")
    args = parser.parse_args(argv)

    log, frame_times, names, raw = None, [], [], []
    try:
        for item in args.inputs:
            kind, text = read_input(item)
            names.append(display_name(item, not args.no_anonymise))
            if kind == "frames":
                raw.append((item, text))
            elif log is None:
                log = parse_log(text.splitlines())
            else:
                raise ValueError("pass one play.log per report; separate conditions must not be pooled")
        if args.frames:
            _, text = read_input(args.frames)
            raw.append((args.frames, text))
        if len(raw) > 1:
            raise ValueError("use one raw capture per report; do not pool clocks or join runs")
        if raw:
            path, text = raw[0]
            native = log is not None and log["diag_csv"] == [(Path(path).name.casefold(), 1)]
            frame_times = parse_frames(text, verified_native=native)
            if not frame_times:
                raise ValueError("no recognised raw title intervals; generic, shown and generated clocks are not title FPS")
    except (OSError, ValueError, zipfile.BadZipFile) as exc:
        print(f"log_report: {anonymise(exc)}", file=sys.stderr)
        return 2
    if log is None:
        log = parse_log([])
    report = summarise(log, frame_times or None, min_draws=args.min_draws)
    if raw:
        header, _ = raw_header(raw[0][1])
        report["raw_title_scope"] = "recorded intervals only; no implicit gameplay filter"
        if header[:5] == ("s", "ms", "median_ms", "late", "draws"):
            report["warnings"].append("LARP_STUTTER omits intervals >=5 s at capture; title lows apply only to recorded rows")
    report["source"] = ", ".join(names)
    if args.json:
        def clean(value):
            if isinstance(value, dict):
                return {key: clean(item) for key, item in value.items()}
            if isinstance(value, (list, tuple)):
                return [clean(item) for item in value]
            return anonymise(value) if isinstance(value, str) else value
        print(json.dumps(report if args.no_anonymise else clean(report), indent=2, default=str))
    else:
        text = render(report, report["source"])
        print(anonymise(text) if not args.no_anonymise else text, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
