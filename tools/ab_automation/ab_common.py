"""Shared A/B measurement logic for LumeGX-RDNA1 (local tooling only).

Definitions are fixed by integration/AB-CHECKLIST.md sections 2, 3 and 9:
nearest-rank percentiles, worst-k lows, three clocks never pooled, claim
sample counts n>=3000 (p99/1% low) and n>=30000 (p99.9/0.1% low), ABBA
blocks, block (never frame) bootstrap.  Python standard library only.

Nothing here changes rendering, settings or quality; it only measures.
"""
from __future__ import annotations

import csv
import hashlib
import io
import json
import math
import os
import random
import re
import statistics
from dataclasses import dataclass, field

# --- sample-count rules (checklist section 3) -------------------------------
CLAIM_N_P99 = 3000        # k=30 tail frames: minimum for a p99/1%-low claim
CLAIM_N_P999 = 30000      # k=30 tail frames: minimum for a p99.9/0.1% claim
STRONG_N_P99 = 10000
STRONG_N_P999 = 100000
MIN_BLOCKS_CLAIM = 8      # 2 ABBA sessions
MIN_BOOTSTRAP_REPS_CLAIM = 1000  # at least 25 draws in each 2.5% tail
MIN_BLOCKS_CLAIM_01 = 16  # 4 ABBA sessions for 0.1%

# --- pass/fail thresholds (checklist section 9) ------------------------------
P99_MIN_PCT, P99_MIN_MS, P99_HARD_WORSE_PCT = 5.0, 2.0, 2.0
P95_MIN_PCT, P95_MIN_MS, P95_HARD_WORSE_PCT = 3.0, 1.5, 2.0
P50_INVESTIGATE_WORSE_PCT = 1.0
P999_MIN_PCT, P999_HARD_WORSE_PCT = 5.0, 5.0
NEW_HITCH_MS = 250.0

FRAME_COLUMNS = ("title_frame_ms",)  # Generic/present intervals do not establish rendered-title FPS.
SHOWN_COLUMNS = ("present_interval_ms", "shown_interval_ms", "picture_interval_ms", "interval_ms",
                 "frame_ms", "ms")
SEGMENT_COLUMNS = ("segment", "phase", "state")
GAMEPLAY_VALUES = {"gameplay", "game", "play", "in_game", "ingame", "measured"}
COVARIATE_COLUMNS = {  # column -> aggregation across pooled frames
    "audio_dry": "sum", "audio_dry_blocks": "sum",
    "dropped_indirect": "mean", "dropped_draws": "mean",
    "vram_over_mb": "max", "vram_used_mb": "max", "shared_mb": "max",
    "draws": "median",
}


def nearest_rank(sorted_values, share):
    """t_(ceil(share*n)) on an ascending sequence; share in (0, 1]."""
    if not sorted_values:
        raise ValueError("nearest_rank of empty data")
    k = max(1, math.ceil(share * len(sorted_values)))
    return sorted_values[k - 1], k


def worst_k_low_fps(sorted_values, share):
    """Inverted mean of the slowest ceil(share*n) frames, in fps."""
    n = len(sorted_values)
    k = max(1, math.ceil(share * n))
    tail = sorted_values[n - k:]
    return 1000.0 / (sum(tail) / k), k


@dataclass
class StreamStats:
    n: int
    mean_fps: float
    p50: float
    p95: float
    p99: float
    p999: float
    low_1pct_fps: float
    low_01pct_fps: float
    fps_at_p99: float
    fps_at_p999: float
    longest: float
    pct_over_50ms: float
    pct_over_2x_median: float
    delta_median: float | None
    delta_p95: float | None
    k_p99: int
    k_p999: int
    count_over_250ms: int

    def grade_p99(self, blocks):
        return grade(self.n, blocks, CLAIM_N_P99, MIN_BLOCKS_CLAIM)

    def grade_p999(self, blocks):
        return grade(self.n, blocks, CLAIM_N_P999, MIN_BLOCKS_CLAIM_01)

    def as_dict(self):
        return dict(vars(self))


def grade(n, blocks, claim_n, min_blocks):
    """SCREENING unless both the frame count and ABBA block count suffice."""
    if n >= claim_n and blocks >= min_blocks:
        return "CLAIM"
    if n >= claim_n:
        return "SCREENING(blocks)"
    return "SCREENING"


def summarise_intervals(values, deltas=None):
    """Pooled stats from raw intervals.  Never average window percentiles."""
    vals = [float(v) for v in values if v is not None and float(v) > 0]
    if not vals:
        raise ValueError("no positive frame intervals")
    s = sorted(vals)
    n = len(s)
    p50, _ = nearest_rank(s, 0.50)
    p95, _ = nearest_rank(s, 0.95)
    p99, _ = nearest_rank(s, 0.99)
    p999, _ = nearest_rank(s, 0.999)
    # k = tail frames the percentile rests on (checklist section 3 table:
    # n=3000 -> k=30 at p99; n=30000 -> k=30 at p99.9).
    k99 = max(1, math.ceil(0.01 * n))
    k999 = max(1, math.ceil(0.001 * n))
    low1, _ = worst_k_low_fps(s, 0.01)
    low01, _ = worst_k_low_fps(s, 0.001)
    if deltas is None:  # single contiguous block only
        deltas = [abs(b - a) for a, b in zip(vals, vals[1:])]
    ds = sorted(deltas)
    return StreamStats(
        n=n, mean_fps=n / (sum(s) / 1000.0), p50=p50, p95=p95, p99=p99,
        p999=p999, low_1pct_fps=low1, low_01pct_fps=low01,
        fps_at_p99=1000.0 / p99, fps_at_p999=1000.0 / p999,
        longest=s[-1],
        pct_over_50ms=100.0 * sum(v > 50 for v in s) / n,
        pct_over_2x_median=100.0 * sum(v > 2 * p50 for v in s) / n,
        delta_median=nearest_rank(ds, 0.50)[0] if ds else None,
        delta_p95=nearest_rank(ds, 0.95)[0] if ds else None,
        k_p99=k99, k_p999=k999,
        count_over_250ms=sum(v > NEW_HITCH_MS for v in s))


@dataclass
class Block:
    label: str               # "A" or "B"
    name: str
    intervals: list
    covariates: dict = field(default_factory=dict)
    excluded: int = 0        # menu/load/transition rows dropped by segment

    capture_sha256: str = ""
    clock: str = ""
    gameplay_tagged: bool = False

    @property
    def deltas(self):
        return [abs(b - a) for a, b in zip(self.intervals, self.intervals[1:])]

    def stats(self):
        return summarise_intervals(self.intervals, self.deltas)


def _pick(row, names):
    lower = {k.strip().lower(): v for k, v in row.items() if k}
    for name in names:
        if name in lower and str(lower[name]).strip() != "":
            return lower[name]
    return None


def parse_block_text(text, label, name, stream="title",
                     gameplay_only=True):
    """Parse CSV/TSV raw intervals.  Window-percentile-only input is refused:
    there is no interval column to pool, which is the point (section 0)."""
    sample = text[:4096]
    delim = "\t" if sample.count("\t") >= sample.count(",") else ","
    rows = list(csv.DictReader(io.StringIO(text), delimiter=delim))
    if not rows:
        raise ValueError(f"{name}: no data rows")
    cols = FRAME_COLUMNS if stream == "title" else SHOWN_COLUMNS
    if _pick(rows[0], cols) is None:
        raise ValueError(
            f"{name}: no interval column {cols}; window percentiles cannot "
            "be pooled -- preserve raw intervals (checklist section 0)")
    intervals, excluded = [], 0
    gameplay_tagged = True
    cov = {c: [] for c in COVARIATE_COLUMNS}
    # Both spellings name one producer counter; mixing them across A/B
    # must not skip the audio regression check. Do not sum aliases twice.
    for row in rows:
        seg = _pick(row, SEGMENT_COLUMNS)
        gameplay_tagged &= seg is not None
        if gameplay_only and seg is not None and \
                str(seg).strip().lower() not in GAMEPLAY_VALUES:
            excluded += 1
            continue
        raw = _pick(row, cols)
        try:
            v = float(raw)
        except (TypeError, ValueError) as exc:
            raise ValueError(f"{name}: invalid {stream} interval") from exc
        if not math.isfinite(v) or v <= 0:
            raise ValueError(f"{name}: invalid {stream} interval {v}")
        intervals.append(v)
        legacy = _pick(row, ("audio_dry_blocks",))
        if legacy is not None:
            current = _pick(row, ("audio_dry",))
            if current is not None:
                try:
                    equal = float(current) == float(legacy)
                except ValueError:
                    equal = False
                if not equal:
                    raise ValueError(f"{name}: contradictory audio dry counters")
            row["audio_dry"] = legacy
        for c in cov:
            if c == "audio_dry_blocks":
                continue
            got = _pick(row, (c,))
            if got is not None:
                try:
                    x = float(got)
                    if math.isfinite(x) and x >= 0:
                        cov[c].append(x)
                except ValueError:
                    pass
    if not intervals:
        raise ValueError(f"{name}: no gameplay intervals after segment filter")
    covariates = {}
    for c, vals in cov.items():
        if len(vals) == len(intervals):  # partial columns cannot clear the evidence gate
            agg = COVARIATE_COLUMNS[c]
            covariates[c] = (sum(vals) if agg == "sum" else
                             max(vals) if agg == "max" else
                             statistics.median(vals) if agg == "median"
                             else sum(vals) / len(vals))
    return Block(label, name, intervals, covariates, excluded, clock=stream,
                 gameplay_tagged=gameplay_tagged and gameplay_only)


def parse_block_file(path, label, stream="title", gameplay_only=True):
    with open(path, "rb") as fh:
        raw = fh.read()
    block = parse_block_text(raw.decode("utf-8-sig"), label, os.path.basename(path),
                             stream, gameplay_only)
    block.capture_sha256 = hashlib.sha256(raw).hexdigest()
    return block


def validate_abba(blocks):
    """Order must be A B B A repeated (either start condition allowed).
    Returns list of problems; empty means valid ABBA."""
    labels = [b.label for b in blocks]
    problems = []
    if len(labels) % 4:
        problems.append(f"{len(labels)} blocks is not whole ABBA sessions "
                        "(multiple of 4)")
    for i in range(0, len(labels) - 3, 4):
        quad = labels[i:i + 4]
        if quad not in (["A", "B", "B", "A"], ["B", "A", "A", "B"]):
            problems.append(f"blocks {i + 1}-{i + 4} are {''.join(quad)}, "
                            "not ABBA/BAAB")
    if set(labels) != {"A", "B"}:
        problems.append("need both A and B blocks")
    return problems


def pool(blocks, label):
    sel = [b for b in blocks if b.label == label]
    intervals = [v for b in sel for v in b.intervals]
    deltas = [d for b in sel for d in b.deltas]  # never across block joins
    stats = summarise_intervals(intervals, deltas)
    cov = {}
    for c, agg in COVARIATE_COLUMNS.items():
        if agg == "mean":
            measured = [b for b in sel if c in b.covariates]
            if measured:
                cov[c] = sum(b.covariates[c] * len(b.intervals) for b in measured) / sum(len(b.intervals) for b in measured)
            continue
        vals = [b.covariates[c] for b in sel if c in b.covariates]
        if vals:
            cov[c] = (sum(vals) if agg == "sum" else max(vals)
                      if agg in ("max",) else statistics.median(vals))
    return stats, cov, len(sel)


def block_bootstrap_ci(blocks, metric, reps=2000, seed=20261222):
    """95% CI for (B - A) of `metric(stats)`, resampling whole blocks.
    Frames/loops are autocorrelated: never bootstrap frames, no t-tests."""
    by = {lab: [b for b in blocks if b.label == lab] for lab in "AB"}
    if min(len(by["A"]), len(by["B"])) < 2:
        return None
    rng = random.Random(seed)
    diffs = []
    for _ in range(reps):
        vals = {}
        for lab in "AB":
            picked = [rng.choice(by[lab]) for _ in by[lab]]
            iv = [v for b in picked for v in b.intervals]
            vals[lab] = metric(summarise_intervals(iv, []))
        diffs.append(vals["B"] - vals["A"])
    diffs.sort()
    return (diffs[int(0.025 * reps)], diffs[min(reps - 1, int(0.975 * reps))])


@dataclass
class Verdict:
    status: str              # PASS / FAIL / INVESTIGATE / SCREENING
    reasons: list = field(default_factory=list)
    hard_fails: list = field(default_factory=list)
    evidence_gaps: list = field(default_factory=list)

    @property
    def exit_code(self):
        return {"PASS": 0, "FAIL": 1, "INVESTIGATE": 1, "SCREENING": 2}[self.status]


def _pct_better(a, b):
    """Positive = B faster (lower ms)."""
    return 100.0 * (a - b) / a if a else 0.0


def judge(blocks, iq_verdict=None, bootstrap_reps=2000, *, manifests=(), iq_reports=None):
    """Section-9 verdict for B vs A on the title stream."""
    a, a_cov, na = pool(blocks, "A")
    b, b_cov, nb = pool(blocks, "B")
    v = Verdict("PASS")
    screening = a.grade_p99(na + nb) != "CLAIM" or b.grade_p99(na + nb) != "CLAIM"

    if iq_verdict and str(iq_verdict).upper() == "FAIL":
        v.hard_fails.append("screenshot IQ gate FAIL: IQ tradeoff, not a fix")
    # Covariate hard fails: any increase fails regardless of fps.
    for col, wording in (("audio_dry", "audio dry blocks increased"),
                         ("audio_dry_blocks", "audio dry blocks increased"),
                         ("dropped_indirect", "dropped indirect increased"),
                         ("dropped_draws", "dropped draws increased"),
                         ("vram_over_mb", "VRAM over-budget increased"),
                         ("shared_mb", "shared/paging MB increased")):
        if col in a_cov and col in b_cov and b_cov[col] > a_cov[col]:
            v.hard_fails.append(f"{wording} ({a_cov[col]:g} -> {b_cov[col]:g})")
    # Draws-matched rule: median draws differing >2% discards the pair.
    if "draws" in a_cov and "draws" in b_cov and a_cov["draws"]:
        if abs(b_cov["draws"] - a_cov["draws"]) / a_cov["draws"] > 0.02:
            v.hard_fails.append(
                f"median draws differ >2% ({a_cov['draws']:g} -> "
                f"{b_cov['draws']:g}): pair discarded by rule, not evidence")

    p99_pct, p99_ms = _pct_better(a.p99, b.p99), a.p99 - b.p99
    p95_pct, p95_ms = _pct_better(a.p95, b.p95), a.p95 - b.p95
    if -p99_pct > P99_HARD_WORSE_PCT:
        v.hard_fails.append(f"p99 {-p99_pct:.1f}% worse (>2% hard fail)")
    if -p95_pct > P95_HARD_WORSE_PCT:
        v.hard_fails.append(f"p95 {-p95_pct:.1f}% worse (>2% hard fail)")
    if b.count_over_250ms > a.count_over_250ms:
        v.hard_fails.append(
            f"new >250ms gameplay frames ({a.count_over_250ms} -> "
            f"{b.count_over_250ms})")
    claim01 = (a.grade_p999(na + nb) == "CLAIM"
               and b.grade_p999(na + nb) == "CLAIM")
    if claim01 and -_pct_better(a.p999, b.p999) > P999_HARD_WORSE_PCT:
        v.hard_fails.append("p99.9 >5% worse at claim-grade n (hard fail)")

    ci = block_bootstrap_ci(blocks, lambda s: s.p99, bootstrap_reps)
    ci_ok = ci is not None and ci[1] < 0  # B-A p99 entirely below zero
    v.reasons.append(
        f"p99 {a.p99:.1f}->{b.p99:.1f}ms ({p99_pct:+.1f}%, {p99_ms:+.1f}ms; "
        f"need >={P99_MIN_PCT:g}% and >={P99_MIN_MS:g}ms, block-bootstrap "
        f"95% CI of B-A {('%.1f..%.1fms' % ci) if ci else 'unavailable'})")
    v.reasons.append(
        f"p95 {a.p95:.1f}->{b.p95:.1f}ms ({p95_pct:+.1f}%, {p95_ms:+.1f}ms; "
        f"need >={P95_MIN_PCT:g}% and >={P95_MIN_MS:g}ms)")
    v.reasons.append(
        f"1% low {a.low_1pct_fps:.2f}->{b.low_1pct_fps:.2f}fps "
        f"(1000/p99 {a.fps_at_p99:.2f}->{b.fps_at_p99:.2f}); "
        f"0.1% low {a.low_01pct_fps:.2f}->{b.low_01pct_fps:.2f}fps "
        f"[{a.grade_p999(na + nb) if a.n <= b.n else b.grade_p999(na + nb)}]")
    if -_pct_better(a.p50, b.p50) > P50_INVESTIGATE_WORSE_PCT:
        v.reasons.append(f"p50 >1% worse ({a.p50:.1f}->{b.p50:.1f}ms): "
                         "investigate before any claim")
        if not v.hard_fails:
            v.status = "INVESTIGATE"

    claim_met = (p99_pct >= P99_MIN_PCT and p99_ms >= P99_MIN_MS and ci_ok
                 and p95_pct >= P95_MIN_PCT and p95_ms >= P95_MIN_MS)
    if v.hard_fails:
        v.status = "FAIL"
    elif screening:
        v.status = "SCREENING"
        v.reasons.append(
            f"SCREENING: n A={a.n} B={b.n}, blocks={na + nb}; a p99/1% claim "
            f"needs n>={CLAIM_N_P99} per condition and >={MIN_BLOCKS_CLAIM} "
            f"ABBA blocks (0.1%: n>={CLAIM_N_P999}, >={MIN_BLOCKS_CLAIM_01} blocks)")
    elif not claim_met and v.status == "PASS":
        v.status = "FAIL"
        v.reasons.append("claim thresholds not met (see p99/p95 lines above)")
    if v.status in ("PASS", "SCREENING"):
        gaps = evidence_gaps(blocks, manifests, iq_reports or {})
        if bootstrap_reps < MIN_BOOTSTRAP_REPS_CLAIM:
            gaps.append(f"95% block-bootstrap claim requires at least {MIN_BOOTSTRAP_REPS_CLAIM} resamples (got {bootstrap_reps})")
        if gaps:
            v.evidence_gaps = gaps
            v.status = "SCREENING"
            v.reasons += ["missing/comparison evidence: " + msg for msg in gaps]
    return v, a, b, a_cov, b_cov


# --- manifest ---------------------------------------------------------------
REQUIRED_MANIFEST_FIELDS = (
    "build_version", "build_hash", "binary_sha256", "gpu", "driver", "cpu",
    "ram", "display", "settings", "env", "upscaler", "frame_generation",
    "fps_cap", "route_id", "segments", "cache", "capture", "started_at",
    "tier", "condition",
)
_PATH_RE = re.compile(r"(?:[A-Za-z]:\\|/home/|/Users/|\\\\)[^\s\"']*")


def anonymise(value, username=None):
    """Strip home paths / usernames from anything headed for a manifest."""
    if isinstance(value, dict):
        return {k: anonymise(v, username) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [anonymise(v, username) for v in value]
    if isinstance(value, str):
        out = _PATH_RE.sub("<path>", value)
        home = os.path.expanduser("~")
        if home and home != "~":
            out = out.replace(home, "<home>")
        for name in {username, os.environ.get("USERNAME"),
                     os.environ.get("USER")} - {None, ""}:
            out = re.sub(rf"(?i)(?<![\w-]){re.escape(name)}(?![\w-])",
                         "<user>", out)
        return out
    return value


def validate_manifest(manifest):
    """Missing/empty required fields, named.  A block without a complete
    manifest is not evidence; callers must exit non-zero listing these."""
    missing = []
    for f in REQUIRED_MANIFEST_FIELDS:
        val = manifest.get(f) if isinstance(manifest, dict) else None
        if val is None or val == "" or val == {} or val == []:
            missing.append(f)
    cache = manifest.get("cache") if isinstance(manifest, dict) else None
    if isinstance(cache, dict):
        for kind in ("shader", "dstore", "os_file", "in_session"):
            if cache.get(kind) not in ("cold", "warm"):
                missing.append(f"cache.{kind} (cold|warm)")
    elif "cache" not in missing:
        missing.append("cache")
    return missing


def evidence_gaps(blocks, manifests, iq_reports):
    """gate for a *performance claim*; missing evidence never means zero."""
    issues = []
    if len(manifests) != len(blocks):
        issues.append("provide one capture-bound manifest per --block, in the same order")
    if {kind for kind, routes in iq_reports.values()} != {"pair-dir", "burst"}:
        issues.append("provide passing A/A-calibrated pairs and temporal burst IQ reports")
    labels_seen, starts, captures = {}, set(), set()
    fixed = ("gpu", "driver", "cpu", "ram", "display", "tier", "route_id", "cache",
             "settings", "env", "upscaler", "frame_generation", "fps_cap", "segments",
             "capture", "bar_rebar", "host_os", "output_size")
    anchor = None
    for i, b in enumerate(blocks):
        cov = b.covariates
        req = {"draws", "dropped_indirect", "dropped_draws", "vram_over_mb", "vram_used_mb", "shared_mb"}
        missing = sorted(req - cov.keys())
        if not ("audio_dry" in cov or "audio_dry_blocks" in cov):
            missing.append("audio_dry")
        if missing or cov.get("draws", 0) <= 0:
            issues.append(f"block {i + 1}: missing full per-frame telemetry/positive workload: {missing}")
        if b.clock != "title" or not b.gameplay_tagged:
            issues.append(f"block {i + 1}: need explicit gameplay segments and title intervals")
        if not b.capture_sha256 or b.capture_sha256 in captures:
            issues.append(f"block {i + 1}: missing or repeated capture")
        captures.add(b.capture_sha256)
        if i >= len(manifests):
            continue
        m = manifests[i]
        if not isinstance(m, dict) or validate_manifest(m):
            issues.append(f"block {i + 1}: incomplete manifest")
            continue
        if (m["condition"] != b.label or m.get("intervals_sha256") != b.capture_sha256 or
                not re.fullmatch(r"[0-9a-fA-F]{64}", str(m["binary_sha256"]))):
            issues.append(f"block {i + 1}: arm, capture digest or binary digest mismatch")
        size = m.get("output_size") or m["display"]
        dims = re.fullmatch(r"([1-9]\d*)[xX]([1-9]\d*)(?:@\d+(?:\.\d+)?(?:Hz)?)?", size, re.I) if isinstance(size, str) else None
        if not dims:
            issues.append(f"block {i + 1}: require manifest output_size WxH or display WxH@Hz")
        else:
            expected = (m["route_id"], m["tier"], int(dims[1]), int(dims[2]))
            if any(expected not in covered for _, covered in iq_reports.values()):
                issues.append(f"block {i + 1}: IQ does not cover the measured route, tier and full output size")
        iq = m.get("iq_report_sha256")
        if not isinstance(iq, list) or not all(isinstance(d, str) for d in iq) or sorted(iq) != sorted(iq_reports):
            issues.append(f"block {i + 1}: manifest not bound to the IQ reports")
        if not isinstance(m["started_at"], str):
            issues.append(f"block {i + 1}: invalid capture start")
            continue
        if m["started_at"] in starts:
            issues.append(f"block {i + 1}: repeated start time; use independent sessions")
        starts.add(m["started_at"])
        same = [m.get(k) for k in fixed]
        if anchor is None:
            anchor = same
        elif same != anchor:
            issues.append(f"block {i + 1}: fixed settings, host, route or capture policy differ")
        build = tuple(m[k] for k in ("build_hash", "binary_sha256", "build_version"))
        if labels_seen.setdefault(b.label, build) != build:
            issues.append(f"block {i + 1}: mixed builds within arm {b.label}")
    return issues


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def capture_env(prefix="LARP_"):
    """Every LARP_* env var, values anonymised (paths redacted)."""
    return {k: anonymise(v) for k, v in sorted(os.environ.items())
            if k.startswith(prefix)}


def dump_json(obj):
    return json.dumps(obj, indent=2, sort_keys=True) + "\n"
