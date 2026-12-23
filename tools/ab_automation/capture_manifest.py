#!/usr/bin/env python3
"""Capture / validate one A/B block manifest (checklist sections 5 and 10).

Usage:
  capture_manifest.py create --out manifest.json \
      --tier tierA --condition A --route-id street-heavy \
      --build-version 1.0.11 --build-hash 639af72 --binary path/to/larp.exe \
      --gpu "RX 5600 XT 6GB" --driver 24.x --cpu "4C/8T" --ram "16GB" \
      --display "1920x1080@60" --settings settings.json \
      --upscaler "FSR native" --frame-generation off --fps-cap 30 \
      --segments "warmup,gameplay" --cache shader=warm,dstore=warm,os_file=warm,in_session=warm \
      --capture LARP_STUTTER,LARP_CARD_TIMES
  capture_manifest.py validate manifest.json     # exit 3, naming missing fields

LARP_* environment variables are captured automatically with paths redacted;
home paths and the username are anonymised everywhere.  Refusal is the
feature: a block without a complete manifest is not evidence.
Standard library only.
"""
import argparse
import datetime
import json
import os
import platform
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ab_common as ab  # noqa: E402


def _load_settings(spec):
    if spec and os.path.isfile(spec):
        with open(spec, encoding="utf-8-sig") as fh:
            try:
                return json.load(fh)
            except json.JSONDecodeError:
                fh.seek(0)
                return {"raw": fh.read()}
    return {"raw": spec} if spec else None


def _parse_kv(spec, what):
    out = {}
    for part in (spec or "").split(","):
        part = part.strip()
        if not part:
            continue
        if "=" not in part:
            raise SystemExit(f"--{what} entry {part!r} is not key=value")
        k, v = part.split("=", 1)
        out[k.strip()] = v.strip()
    return out


def create(args):
    manifest = {
        "intervals_sha256": ab.sha256_file(args.intervals) if args.intervals else None,
        "iq_report_sha256": sorted(ab.sha256_file(path) for path in args.iq_report),
        "schema": 1,
        "tier": args.tier, "condition": args.condition,
        "route_id": args.route_id,
        "build_version": args.build_version, "build_hash": args.build_hash,
        "binary_sha256": ab.sha256_file(args.binary) if args.binary else args.binary_sha256,
        "gpu": args.gpu, "driver": args.driver, "cpu": args.cpu,
        "ram": args.ram, "display": args.display,
        "bar_rebar": args.bar_rebar, "output_size": args.output_size,
        "settings": _load_settings(args.settings),
        "env": {**ab.capture_env(), **_parse_kv(args.env, "env")},
        "upscaler": args.upscaler,
        "frame_generation": args.frame_generation,
        "fps_cap": args.fps_cap,
        "segments": [s.strip() for s in (args.segments or "").split(",")
                     if s.strip()],
        "cache": _parse_kv(args.cache, "cache"),
        "capture": [s.strip() for s in (args.capture or "").split(",")
                    if s.strip()],
        "started_at": args.started_at or datetime.datetime.now(
            datetime.timezone.utc).isoformat(timespec="seconds"),
        "host_os": platform.platform(),
        "notes": args.notes or "",
    }
    # An empty env/capture is a claim too ("none set"), so record it as such
    # rather than letting validation treat it as missing.
    if not manifest["env"]:
        manifest["env"] = {"_none_set": True}
    if not manifest["capture"]:
        manifest["capture"] = ["none"]
    manifest = ab.anonymise(manifest)
    missing = ab.validate_manifest(manifest)
    if missing:
        print("manifest refused, missing/invalid fields: "
              + ", ".join(missing), file=sys.stderr)
        return 3
    text = ab.dump_json(manifest)
    if args.out:
        with open(args.out, "w", encoding="utf-8") as fh:
            fh.write(text)
        print(f"wrote {args.out}")
    else:
        print(text, end="")
    return 0


def validate(args):
    with open(args.manifest, encoding="utf-8-sig") as fh:
        manifest = json.load(fh)
    missing = ab.validate_manifest(manifest)
    if missing:
        print("invalid manifest, missing/invalid fields: "
              + ", ".join(missing), file=sys.stderr)
        return 3
    print("manifest complete: tier={tier} condition={condition} "
          "route={route_id} build={build_version}@{build_hash}".format(
              **manifest))
    return 0


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("create")
    for flag in ("tier", "condition", "route-id", "build-version",
                 "build-hash", "gpu", "driver", "cpu", "ram", "display",
                 "upscaler", "frame-generation", "segments", "cache"):
        c.add_argument(f"--{flag}")
    binary = c.add_mutually_exclusive_group()
    binary.add_argument("--binary", help="file to SHA-256 (path itself not stored)")
    binary.add_argument("--binary-sha256", type=str.lower)
    c.add_argument("--settings", help="settings JSON/ini file, or raw text")
    c.add_argument("--fps-cap", type=float)
    c.add_argument("--bar-rebar")
    c.add_argument("--output-size", help="capture output WxH; otherwise display must state WxH[@Hz]")
    c.add_argument("--env", help="extra KEY=value,... beyond captured LARP_*")
    c.add_argument("--capture", help="comma list, e.g. LARP_STUTTER")
    c.add_argument("--started-at")
    c.add_argument("--notes")
    c.add_argument("--intervals", help="actual raw per-block CSV; required for a performance claim")
    c.add_argument("--iq-report", action="append", default=[], help="pass the pair-dir and burst JSON files to bind them to this session")
    c.add_argument("--out")
    v = sub.add_parser("validate")
    v.add_argument("manifest")
    args = p.parse_args(argv)
    if args.cmd == "create":
        return create(args)
    return validate(args)


if __name__ == "__main__":
    raise SystemExit(main())
