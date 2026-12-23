#!/usr/bin/env python3
"""Audit locales/*.json against en.json and against keys used in Rust source.

Runtime facts this encodes (crates/larp-core/src/i18n.rs, build.rs):
- lookup falls back selected -> English -> the key itself, so a missing key
  shows English (never crashes); a key missing from English shows the raw key.
- format_template substitutes {0},{1},... and leaves any other brace text
  literal, so placeholder mismatches garble/drop arguments, never crash.
- build.rs rejects duplicate keys, non-English-only keys and malformed keys,
  but does NOT require completeness or placeholder parity (a unit test checks
  placeholder *sets* only). This script covers those gaps.

Exit 1 on errors (would garble/show raw keys); missing/dead are warnings.
Usage: python3 tools/check_i18n.py [--json]
"""
import json, re, sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KEY_RE = re.compile(r"^[a-z0-9_]+(\.[a-z0-9_]+)+$")
LIT_RE = re.compile(r'"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)"')
DIRECT_RE = re.compile(r'(?:i18n::(text|format|lookup)|\b(t))\(\s*"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)"')
DYN_RE = re.compile(r'format!\(\s*"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)*\.)\{')
SUFFIX_RE = re.compile(r'"(\.[a-z0-9_]+(?:\.[a-z0-9_]+)*)"')
PH_RE = re.compile(r"\{([^{}]*)\}")
PRINTF_RE = re.compile(r"%(?:\d+\$)?[sdifxXeEgGc%]")


def load(path):
    dups = []
    def hook(pairs):
        seen, out = set(), {}
        for k, v in pairs:
            if k in seen:
                dups.append(k)
            seen.add(k); out[k] = v
        return out
    data = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=hook)
    return data, dups


def placeholders(text):
    return Counter(PH_RE.findall(text))


def main():
    locales, errors, warnings = {}, [], []
    for path in sorted((ROOT / "locales").glob("*.json")):
        data, dups = load(path)
        locales[data["tag"]] = data
        for d in dups:
            errors.append(f"{path.name}: duplicate key {d}")
        keys = list(data["messages"])
        if keys != sorted(keys):
            warnings.append(f"{path.name}: messages not sorted in file (build.rs sorts, cosmetic)")
    en = locales["en"]["messages"]

    # --- source scan -------------------------------------------------------
    used, direct, dyn_prefixes, suffixes = set(), set(), set(), set()
    for base in ("crates", "apps"):
        for path in (ROOT / base).rglob("*.rs"):
            text = path.read_text(encoding="utf-8", errors="ignore")
            used |= {k for k in LIT_RE.findall(text) if k in en}
            direct |= {(fn or "t", k) for fn, _t, k in DIRECT_RE.findall(text)}
            dyn_prefixes |= set(DYN_RE.findall(text))
            suffixes |= set(SUFFIX_RE.findall(text))
    for fn, k in sorted(direct):
        if k in en:
            continue
        if fn == "lookup":  # call site may supply its own fallback
            warnings.append(f"code: lookup({k!r}) absent from en.json; untranslatable, call-site fallback only")
        else:
            errors.append(f"code: key {k!r} passed to i18n::{fn} but absent from en.json (raw key would show)")
    possibly = {k for k in en if any(k.startswith(p) for p in dyn_prefixes)}
    dead = sorted(set(en) - used - possibly)

    # --- per-locale --------------------------------------------------------
    report = {}
    seen_ids = {}
    for tag, data in sorted(locales.items()):
        for ident in [tag, *data.get("aliases", [])]:
            if ident.lower() in seen_ids:
                errors.append(f"{tag}: tag/alias {ident!r} also claimed by {seen_ids[ident.lower()]}")
            seen_ids[ident.lower()] = tag
        msgs = data["messages"]
        missing = sorted(set(en) - set(msgs))
        extra = sorted(set(msgs) - set(en))
        ph_bad, identical, empty = [], 0, []
        for k, v in msgs.items():
            if not KEY_RE.match(k):
                errors.append(f"{tag}: malformed key {k!r}")
            if not v.strip():
                empty.append(k)
            if k in en and tag != "en":
                if placeholders(v) != placeholders(en[k]):
                    ph_bad.append(k)
                if v == en[k]:
                    identical += 1
            for tok in PH_RE.findall(v):
                if not tok.isdigit():
                    errors.append(f"{tag}: {k}: non-numeric placeholder {{{tok}}} stays literal")
            if v.count("{") != v.count("}"):
                errors.append(f"{tag}: {k}: unbalanced braces")
            if PRINTF_RE.search(v):
                errors.append(f"{tag}: {k}: printf-style token {PRINTF_RE.search(v).group(0)!r} stays literal")
            if re.search(r"\b(TODO|FIXME|XXX)\b|(?i:\blorem\b)", v):  # case-sensitive: es/pt "todo" = all
                warnings.append(f"{tag}: {k}: placeholder-looking value {v!r}")
        for k in extra:
            errors.append(f"{tag}: key {k} has no English text (build.rs rejects)")
        for k in ph_bad:
            errors.append(f"{tag}: {k}: placeholders {sorted(placeholders(msgs[k]))} != en {sorted(placeholders(en[k]))}")
        for k in empty:
            errors.append(f"{tag}: {k}: empty value")
        report[tag] = dict(keys=len(msgs), missing=len(missing), extra=len(extra),
                           placeholder_mismatch=len(ph_bad), identical_to_en=identical,
                           empty=len(empty), missing_keys=missing)

    summary = dict(en_keys=len(en), used_literal=len(used), direct_keys=len(direct),
                   dynamic_prefixes=sorted(dyn_prefixes), key_suffix_literals=sorted(suffixes),
                   possibly_used_dynamic=len(possibly - used), dead_candidates=dead,
                   locales={t: {k: v for k, v in r.items() if k != "missing_keys"}
                            for t, r in report.items()},
                   errors=errors, warnings=warnings)
    if "--json" in sys.argv:
        print(json.dumps({**summary, "missing_by_locale":
                          {t: r["missing_keys"] for t, r in report.items()}}, indent=1, ensure_ascii=False))
    else:
        print(f"en keys={len(en)} literal-used={len(used)} direct={len(direct)} "
              f"dynamic-prefixes={sorted(dyn_prefixes)} suffix-literals={sorted(suffixes)}")
        print(f"dead candidates (not literal, not under a dynamic prefix): {len(dead)} {dead}")
        for tag, r in sorted(report.items()):
            print(f"{tag:6} keys={r['keys']:4} missing={r['missing']:4} extra={r['extra']} "
                  f"placeholder_mismatch={r['placeholder_mismatch']} identical_to_en={r['identical_to_en']} empty={r['empty']}")
        for w in warnings:
            print("WARN", w)
        for e in errors:
            print("ERROR", e)
        print("RESULT", "FAIL" if errors else "OK (warnings only)")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
