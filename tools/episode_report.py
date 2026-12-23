"""Offline LumeGX evidence screening. No game instrumentation, automatic quality or performance verdict."""
import argparse
import csv
import json
import math
import re
from bisect import bisect_right
from collections import defaultdict
from datetime import timedelta
from pathlib import Path

import log_report

TITLE = log_report.NATIVE_DIAG
U64 = 2**64 - 1


def unsigned(text, maximum=U64):
    if not re.fullmatch(r'[0-9]+', text) or int(text) > maximum:
        raise ValueError("invalid unsigned integer in capture")
    return int(text)


def title_rows(stream, banners, basename):
    if banners != [(basename.casefold(), 1)]:
        raise ValueError("need exactly one matching basename with sample=1 in this session's log")
    csvrows = csv.reader(stream, strict=True)
    if tuple(next(csvrows, ())) != TITLE:
        raise ValueError("exact native nine-column title CSV required")
    out = []
    prev_t = None
    discontinuities = 0
    prev_token = None
    for row in csvrows:
        if len(row) != len(TITLE):
            raise ValueError("missing or extra column")
        v = [unsigned(c, 2**32 - 1 if i == 2 else U64) for i, c in enumerate(row)]
        token, t, interval = v[:3]
        if prev_t is not None and t <= prev_t:
            raise ValueError("capture time did not advance; separate runs, never stitch them")
        if prev_token is not None and token != prev_token + 1:
            discontinuities += 1
        if prev_t is None:
            if interval != 0:
                raise ValueError("missing first title row; select a route from a complete input instead")
        elif interval == 0 or interval == 2**32 - 1:
            raise ValueError("zero or saturated title interval after first row")
        else:
            out.append(v)
        prev_t, prev_token = t, token
    if not out:
        raise ValueError("no measured title interval")
    return out, discontinuities


def quantile(sorted_us, n, d):
    return sorted_us[(n * len(sorted_us) + d - 1) // d - 1]


def title_summary(rows):
    us = sorted(r[2] for r in rows)
    n = len(us)
    if not n:
        raise ValueError("empty title segment")
    k = (n + 99) // 100
    # For a 30-Hz target, 33,333 and 33,334 us straddle integer clock rounding.
    # Treat the one-microsecond rounding band as on-time for threshold counts.
    deadline = 33334
    episodes = []
    active = []
    def close():
        if not active:
            return
        episodes.append({"first_ordinal": active[0][0], "last_ordinal": active[-1][0],
                         "n": len(active), "worst_ms": max(r[2] for _, r in active) / 1000,
                         "excess_over_30hz_ms": sum(max(0, r[2] - 1e6/30) for _, r in active)/1000,
                         "queue_nonempty_at_return": sum(r[7] > 0 for _, r in active),
                         "compilers_active_at_return": sum(r[8] > 0 for _, r in active),
                         "hitches_over50": sum(r[2] > 50000 for _, r in active)})
        active.clear()
    for i, r in enumerate(rows, 1):
        if active and r[0] != active[-1][1][0]+1:
            close()  # Origin tokens are not present IDs: never bridge an uncertain boundary.
        if r[2] > deadline:
            active.append((i, r))
        else:
            close()
    close()
    return {"status": "screening_only", "clock": "title-present return", "n": n,
            "mean_fps": n * 1e6/sum(us), "p50_ms": quantile(us,1,2)/1000,
            "p95_ms": quantile(us,95,100)/1000, "p99_ms": quantile(us,99,100)/1000,
            "slow1_k": k, "inverted_slowest1pct_mean_fps": k * 1e6 / sum(us[-k:]),
            "p99_minimum_3000_met": n >= 3000, "over50": sum(t > 50000 for t in us),
            "max_ms": us[-1]/1000, "over30hz_count_1us_tolerance": sum(t > deadline for t in us),
            "observed_over30hz_runs_split_at_origin_discontinuities": len(episodes),
            "top_episodes_by_excess": sorted(episodes,key=lambda e:-e['excess_over_30hz_ms'])[:8],
            "drops_nohost":sum(r[4] for r in rows), "drops_indirect":sum(r[5] for r in rows),
            "fg_pacer_shown_pictures_not_generated_only":sum(r[6] for r in rows),
            "frame_tags":"origin waits, not present IDs; file boundaries may be unflushed",
            "flags": ["no FG activity does not establish FG mode off", "queue gauges do not measure foreground stalls",
                      "no GPU, residency, IQ, or causal attribution from these rows"]}


def logged_summary(log, last_minutes=None):
    timed = [w for w in log["windows"] if w["at"]]
    if not timed:
        raise ValueError("no timestamped throughput windows")
    end = max(w["at"] for w in timed)
    after = end - timedelta(minutes=last_minutes) if last_minutes is not None else None
    pick = lambda w: w.get("at") and (not after or w["at"] >= after) and w["at"] <= end
    selected = [w for w in timed if pick(w)]
    def near_present(w):
        pr = w['present']
        return pr and pr['at'] and pr['frames'] > 0 and 0 <= pr['over_50'] <= pr['frames'] and w['ms']>0 and (
            0 <= (w['at'] - pr['at']).total_seconds() < 0.25)
    def summarise(ws):
        paired = [w for w in ws if near_present(w)]
        if not paired:
            return {"window_count":len(ws), "paired_windows":0, "observed_intervals":None}
        n = sum(w["present"]["frames"] for w in paired)
        # Screen only: FPS/ms rounded to one decimal. Stable tails require raw rows.
        measured_ms = sum(w['ms'] * w['present']['frames'] for w in paired)
        slow = sum(w["present"]["over_50"] for w in paired)
        return {"window_count":len(ws), "paired_windows":len(paired), "observed_intervals":n,
                "approx_fps_from_rounded_window_ms": n * 1000/measured_ms if measured_ms else None,
                "hitches_over50":slow, "percent_over50":100*slow/n if n else None,
                "worst_observed_window_max_ms":max(w['present']['longest'] for w in paired),
                "windows_with_any_hitch":sum(w['present']['over_50']>0 for w in paired),
                "windows_below_30fps":sum(w['fps']<30 for w in paired)}
    buckets = [(0,5000),(5000,7000),(7000,10000),(10000,2**64)]
    mem = [w for w in log['card'] if pick(w) and w['budget']>0]
    waits = [w for w in log['waits'] if pick(w)]
    return {"status":"windowed_screening_only", "scope":"rows with report ends in requested period; first window may straddle cutoff",
            "all":summarise(selected),
            "by_mean_draws_per_window": {str(lo):summarise([w for w in selected if lo<=w['draws']<hi]) for lo,hi in buckets},
            "known_budget_samples":len(mem), "overbudget_samples":sum(w['used']>w['budget'] for w in mem),
            "explicit_pipeline_wait_rows":len(waits),
            "reported_wait_count":sum(w['waits'] for w in waits) if waits else None,
            "reported_thread_wait_ms_sum":sum(w['total_ms'] for w in waits) if waits else None,
            "five_heaviest_hitch_windows":[{"utc_end":w['at'].isoformat()+"Z","mean_draws":w['draws'],
                "max_ms":w['present']['longest'],"over50":w['present']['over_50'],
                "intervals":w['present']['frames']} for w in sorted((w for w in selected if w['draws']>=5000
                and near_present(w)),
                key=lambda w:-w['present']['longest'])[:5]],
            "uncertainty":"different counters/windows; no per-frame, residency attribution, hardware GPU utilisation or IQ claim"}


class Union:
    """Cumulative wall coverage on ONE CPU clock, not summed thread time."""
    def __init__(self, spans):
        merged = []
        for a, b in sorted(spans):
            if a == b:
                continue
            if merged and a <= merged[-1][1]:
                merged[-1] = (merged[-1][0], max(b, merged[-1][1]))
            else:
                merged.append((a, b))
        self.ends = [b for _, b in merged]
        self.starts = [a for a, _ in merged]
        self.prefix = [0]
        for a, b in merged:
            self.prefix.append(self.prefix[-1] + b - a)

    def before(self, t):
        i = bisect_right(self.ends, t)
        return self.prefix[i] + (max(0, t-self.starts[i]) if i < len(self.starts) else 0)


def timeline_summary(stream):
    csvrows = csv.reader(stream, strict=True)
    if next(csvrows, []) != 'kind,tag,tid,t0_ns,t1_ns,arg,extra'.split(','):
        raise ValueError("need native CPU timeline, not GPU link rows")
    groups, flips = defaultdict(list), {}
    # Pinned to 1.0.11 submitzones::{Place,Kind} / timeline::{TICK..WITHIN}.
    for row in csvrows:
        if len(row) != 7:
            raise ValueError("wrong CPU timeline row length")
        kind, tag, tid, a, b, arg, extra = map(unsigned, row)
        if b < a or kind > 5 or (kind in (3,4) and arg > 25) or (kind == 5 and arg > 1):
            raise ValueError("invalid CPU time or unknown event for 1.0.11")
        if kind == 1:
            if tag in flips:
                raise ValueError("duplicate flip token; possible joined captures")
            flips[tag] = a
        if kind == 0:
            groups['tick_envelope'].append((a,b))
        if kind == 2:
            groups['record_list_envelope_not_busy'].append((a,b))
        if kind == 3 and arg in (17,22,25):
            groups[{17:'queue_call',22:'present_call',25:'frame_wait_call'}[arg]].append((a,b))
        if kind == 5:
            groups[{0:'landing_wait',1:'submission_lock_wait'}[arg]].append((a,b))
        if kind == 4 and arg in (0,2,16,19):
            groups['wait_stage_envelope'].append((a,b))
    unions = {name: Union(spans) for name, spans in groups.items()}
    ordered = sorted(flips.items())
    longest, gaps = [], 0
    for (tag, a), (endtag, b) in zip(ordered, ordered[1:]):
        if b <= a:
            raise ValueError("nonmonotonic flip boundaries")
        if endtag != tag+1:
            gaps += 1
            continue
        entry = {'flip':tag, 'elapsed_ms':(b-a)/1e6}
        if len(longest) < 8 or entry['elapsed_ms'] > longest[-1]['elapsed_ms']:
            entry['cpu_wall_coverage_ms'] = {name:(u.before(b)-u.before(a))/1e6 for name,u in unions.items()}
            longest = sorted(longest+[entry], key=lambda x:-x['elapsed_ms'])[:8]
    if not longest:
        raise ValueError("need two consecutive update flip starts")
    return {'status':'screening_only','clock':'update-thread flip starts, NOT title presents',
            'complete_intervals':len(ordered)-1-gaps,'missing_tag_ranges_excluded':gaps,'longest_intervals':longest,
            'warnings':['Coverage clipped to real timestamp overlaps, including events tagged on a different flip.',
            'Within each category time is unioned across threads. Categories overlap; never add them.',
            'Missing categories are unobserved. Overlapping waits are not necessarily on the critical thread.',
            'No GPU clock, RSS, resource lifetime, title FPS or per-frame IQ inference.']}


def main(argv=None):
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--log",type=Path)
    p.add_argument("--timeline",type=Path,help="standalone CPU flip report; never combine clock domains")
    p.add_argument("--native",type=Path,help="optional exact title CSV from this run")
    p.add_argument("--last-minutes",type=float,help="aggregate only; by log report end time")
    p.add_argument("--segment",nargs=2,type=int,metavar=("FIRST","LAST"),help="1-based measured title row ordinals, inclusive")
    a=p.parse_args(argv)
    if a.timeline:
        if a.log or a.native or a.segment or a.last_minutes is not None:
            p.error("timeline is a standalone clock")
        with a.timeline.open(encoding="utf-8-sig",newline="") as f:
            print(json.dumps(timeline_summary(f),indent=2,allow_nan=False))
        return
    if not a.log:
        p.error("need a log or a standalone CPU timeline")
    if a.last_minutes is not None and (not math.isfinite(a.last_minutes) or a.last_minutes <= 0 or a.native):
        p.error("last-minutes must be positive and is aggregate only")
    if a.segment and not a.native:
        p.error("a measured-row segment requires native CSV")
    with a.log.open(encoding='utf-8-sig', errors='replace') as f:
        log=log_report.parse_log(f)
    if a.native:
        with a.native.open(encoding='utf-8-sig', newline='') as f:
            rows, jumps=title_rows(f,log['diag_csv'],a.native.name)
        lo,hi=a.segment or (1,len(rows))
        if not 1<=lo<=hi<=len(rows):
            p.error("segment out of bounds")
        report=title_summary(rows[lo-1:hi])
        report.update({"capture_token_discontinuities":jumps,"first_measured_ordinal":lo,
                       "last_measured_ordinal":hi,"episode_ordinals_relative_to_selected_segment":True})
    else:
        report=logged_summary(log,a.last_minutes)
    print(json.dumps(report,indent=2,allow_nan=False))


if __name__=='__main__':
    main()
