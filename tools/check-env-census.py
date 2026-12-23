#!/usr/bin/env python3
"""Check docs/environment-variables.md against the env census.

Fails (exit 1) if:
  * any LARP_* variable has more than one row in the env doc,
  * the env-cluster-rows block is missing its markers, is unsorted,
    or contains a duplicate,
  * any variable in the census cluster table
    (docs/environment-variables-census.md, env-cluster-census markers)
    does not have exactly one row in the env doc.

Reports, without failing (use --strict-code to fail), LARP_* names
mentioned in Rust code with no env row. That list is expected to be
long: diagnostics/internal switches are deliberately rowless (see the
census). It is a prompt to add a row for a new user-facing switch.

Usage: python3 tools/check-env-census.py [--root DIR] [--strict-code]
Run from a full checkout; a sparse checkout scans only the code present.
Stdlib only.
"""

import argparse
import collections
import pathlib
import re
import sys

ROW = re.compile(r"^\| `(LARP_[A-Z0-9_]+)`", re.M)
MENTION = re.compile(r"LARP_[A-Z0-9_]+")


def block(text, name):
    m = re.search(
        rf"<!-- {name}:start.*?-->(.*?)<!-- {name}:end -->", text, re.S
    )
    return m.group(1) if m else None


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--root", default=".", help="repo root (default: .)")
    ap.add_argument("--strict-code", action="store_true",
                    help="fail on code-mentioned variables with no row")
    args = ap.parse_args()
    root = pathlib.Path(args.root)
    env_path = root / "docs/environment-variables.md"
    cen_path = root / "docs/environment-variables-census.md"
    errors = []

    env = env_path.read_text(encoding="utf-8")
    rows = ROW.findall(env)
    counts = collections.Counter(rows)
    for var, n in sorted(counts.items()):
        if n > 1:
            errors.append(f"{var}: {n} rows in {env_path} (exactly one allowed)")

    cluster = block(env, "env-cluster-rows")
    if cluster is None:
        errors.append(f"env-cluster-rows markers missing in {env_path}")
        cluster_vars = []
    else:
        cluster_vars = ROW.findall(cluster)
        if cluster_vars != sorted(cluster_vars):
            errors.append("env-cluster-rows block is not alphabetical")
        if len(cluster_vars) != len(set(cluster_vars)):
            errors.append("env-cluster-rows block contains a duplicate")

    if cen_path.exists():
        census = block(cen_path.read_text(encoding="utf-8"),
                       "env-cluster-census")
        if census is None:
            errors.append(f"env-cluster-census markers missing in {cen_path}")
        else:
            for var in ROW.findall(census):
                if counts.get(var, 0) != 1:
                    errors.append(
                        f"{var}: in census cluster table but has "
                        f"{counts.get(var, 0)} env rows (exactly one required); "
                        "if a cluster added its own row, delete the copy "
                        "from the env-cluster-rows block"
                    )
    else:
        errors.append(f"{cen_path} not found")

    code_vars = set()
    for base in ("apps", "crates"):
        for path in (root / base).rglob("*.rs"):
            code_vars.update(MENTION.findall(
                path.read_text(encoding="utf-8", errors="ignore")))
    # Prefixes/fragments built dynamically (LARP_ACHIEVEMENT_, LARP_A, ...)
    # are not variables; keep only plausible full names.
    code_vars = {v for v in code_vars
                 if not v.endswith("_") and len(v) > len("LARP_X")}
    no_row = sorted(code_vars - set(rows))
    if no_row:
        print(f"note: {len(no_row)} LARP_* names mentioned in code have "
              f"no env row (expected for diagnostics/internal switches):")
        print("  " + ", ".join(no_row))
        if args.strict_code:
            errors.append(f"{len(no_row)} code-mentioned variables have "
                          "no env row (--strict-code)")

    print(f"env rows: {len(rows)} total, {len(counts)} unique; "
          f"cluster block: {len(cluster_vars)} rows")
    if errors:
        for e in errors:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print("OK: one row per variable, cluster block sorted, census covered")
    return 0


if __name__ == "__main__":
    sys.exit(main())
