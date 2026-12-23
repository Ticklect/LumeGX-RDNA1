#!/usr/bin/env python3
"""Pool raw frame intervals across ABBA blocks and judge B vs A.

  summarise.py --block A=a1.csv --block B=b1.csv --block B=b2.csv \
               --block A=a2.csv [--block ... 8+ blocks for a claim] \
               [--stream title|shown] [--iq PASS|FAIL] [--json out.json] \
               [--manifest a1.json ...] [--screening-ok]

Title analysis requires title_frame_ms. Generic or present intervals never
establish title FPS. Present intervals can be reported with --stream shown.
Claims additionally need gameplay-tagged intervals, complete critical telemetry
(draws, dropped_draws, dropped_indirect, audio_dry or audio_dry_blocks,
vram_used_mb, vram_over_mb, shared_mb), one matching manifest per block, and
--iq-report files from iq_gate.py pair-dir and burst (both with --json).
Pass those same reports and --intervals CSV to capture_manifest.py create.
A hand-entered --iq PASS alone is not evidence.
Exit: 0 PASS, 1 FAIL/INVESTIGATE, 2 SCREENING (n/blocks below claim grade;
0 with --screening-ok), 3 invalid input/manifest/ABBA order.
Standard library only.
"""
import argparse
import hashlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ab_common as ab  # noqa: E402
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from iq_gate import verify_claim_receipt  # noqa: E402


def _fmt(label, s, blocks_total):
    return (
        f"{label}: n={s.n} mean={s.mean_fps:.2f}fps p50={s.p50:.1f} "
        f"p95={s.p95:.1f} p99={s.p99:.1f}ms(k={s.k_p99}) "
        f"p99.9={s.p999:.1f}ms(k={s.k_p999}) "
        f"1%low={s.low_1pct_fps:.2f}fps(1000/p99={s.fps_at_p99:.2f}) "
        f"0.1%low={s.low_01pct_fps:.2f}fps(1000/p99.9={s.fps_at_p999:.2f})"
        f"[{s.grade_p999(blocks_total)}] longest={s.longest:.1f}ms "
        f">50ms={s.pct_over_50ms:.1f}% >2xmed={s.pct_over_2x_median:.1f}% "
        f"|d|med={s.delta_median if s.delta_median is None else round(s.delta_median, 1)} "
        f"|d|p95={s.delta_p95 if s.delta_p95 is None else round(s.delta_p95, 1)}")


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--block", action="append", required=True,
                   metavar="A|B=FILE", help="in run order; repeat per block")
    p.add_argument("--stream", choices=("title", "shown"), default="title")
    p.add_argument("--manifest", action="append", default=[],
                   help="manifest.json to validate (repeat); any incomplete "
                        "manifest refuses the whole comparison")
    p.add_argument("--iq", choices=("PASS", "FAIL"),
                   help="screenshot IQ gate verdict from screenshot_diff.py")
    p.add_argument("--iq-report", action="append", default=[], help="pair-dir and burst JSON output; repeat for each")
    p.add_argument("--json", help="also write machine-readable summary here")
    p.add_argument("--screening-ok", action="store_true",
                   help="exit 0 only for short, otherwise evidence-complete screening")
    p.add_argument("--bootstrap-reps", type=int, default=2000)
    args = p.parse_args(argv)

    manifests, iq_reports = [], {}
    iq_verdict = args.iq
    try:
        for path in args.manifest:
            with open(path, encoding="utf-8-sig") as fh:
                m = json.load(fh)
            missing = ab.validate_manifest(m)
            if missing:
                raise ValueError(f"{path}: manifest refused: {', '.join(missing)}")
            manifests.append(m)
        for path in args.iq_report:
            with open(path, "rb") as fh:
                raw = fh.read()
            r = json.loads(raw)
            try:
                iq_reports[hashlib.sha256(raw).hexdigest()] = verify_claim_receipt(r)
            except ValueError as exc:
                raise ValueError(f"{path}: {exc}") from exc
        if args.bootstrap_reps < 1:
            raise ValueError("--bootstrap-reps must be positive")
    except (OSError, TypeError, ValueError) as exc:
        print(str(exc), file=sys.stderr)
        return 3

    blocks = []
    try:
        for spec in args.block:
            label, sep, path = spec.partition("=")
            if not sep or label not in ("A", "B"):
                print(f"--block {spec!r} is not A=FILE or B=FILE",
                      file=sys.stderr)
                return 3
            blocks.append(ab.parse_block_file(path, label, args.stream))
    except (OSError, ValueError) as exc:
        print(str(exc), file=sys.stderr)
        return 3

    problems = ab.validate_abba(blocks)
    if problems:
        for prob in problems:
            print(f"ABBA order invalid: {prob}", file=sys.stderr)
        return 3

    total = len(blocks)
    for b in blocks:
        s = b.stats()
        print(f"block {b.label} {b.name}: n={s.n} p50={s.p50:.1f} "
              f"p95={s.p95:.1f} p99={s.p99:.1f}ms excluded={b.excluded}")
    result = {"stream": args.stream, "blocks": total, "conditions": {}}

    if args.stream == "shown":
        # Pacing only: shown/generated pictures never support a lows claim.
        for label in "AB":
            s, cov, _ = ab.pool(blocks, label)
            iv = [v for b in blocks if b.label == label for v in b.intervals]
            under8 = 100.0 * sum(v < 8 for v in iv) / len(iv)
            over25 = 100.0 * sum(v > 25 for v in iv) / len(iv)
            print(f"shown {label}: n={s.n} shown/s={s.mean_fps:.1f} "
                  f"interval p50={s.p50:.1f} p95={s.p95:.1f} "
                  f"p99={s.p99:.1f}ms <8ms={under8:.1f}% >25ms={over25:.1f}%"
                  f"  [pacing only, not title lows]")
            result["conditions"][label] = {
                **s.as_dict(), "pct_under_8ms": under8,
                "pct_over_25ms": over25, "covariates": cov}
        result["verdict"] = "PACING-ONLY"
        if args.json:
            _write(args.json, result)
        return 0

    verdict, a, b, a_cov, b_cov = ab.judge(
        blocks, iq_verdict=iq_verdict, bootstrap_reps=args.bootstrap_reps,
        manifests=manifests, iq_reports=iq_reports)
    print(_fmt("A pooled", a, total))
    print(_fmt("B pooled", b, total))
    if a_cov or b_cov:
        print(f"covariates A={a_cov} B={b_cov}")
    for reason in verdict.reasons:
        print(f"  {reason}")
    for fail in verdict.hard_fails:
        print(f"  HARD FAIL: {fail}")
    print(f"VERDICT: {verdict.status}"
          + (" (SCREENING -- not a claim)" if verdict.status == "SCREENING"
             else ""))
    result["conditions"] = {
        "A": {**a.as_dict(), "covariates": a_cov,
              "grade_p99": a.grade_p99(total),
              "grade_p999": a.grade_p999(total)},
        "B": {**b.as_dict(), "covariates": b_cov,
              "grade_p99": b.grade_p99(total),
              "grade_p999": b.grade_p999(total)}}
    result["verdict"] = verdict.status
    result["reasons"] = verdict.reasons
    result["hard_fails"] = verdict.hard_fails
    if args.json:
        _write(args.json, result)
    if verdict.status == "SCREENING" and args.screening_ok and not verdict.evidence_gaps:
        return 0
    return verdict.exit_code


def _write(path, obj):
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(ab.dump_json(obj))


if __name__ == "__main__":
    raise SystemExit(main())
