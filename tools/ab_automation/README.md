# A/B automation (local measurement tooling)

Implements the measurement protocol in `integration/AB-CHECKLIST.md`
(§§2/3/5/6/9/10) and `full/STUTTER-LOWS.md`. Measurement only: nothing
here changes rendering, settings, defaults or image quality, on RDNA1 or
any other card. Python 3 standard library only; Pillow is an optional
fallback for interlaced PNGs if already installed.

## Tools

- `capture_manifest.py create|validate` — one manifest per block
  (build/version/hash, binary SHA-256, GPU/driver/CPU/RAM/display,
  full settings, every `LARP_*` env var with paths redacted, upscaler,
  FG, fps cap, route/segments, four cache states, capture switches).
  Missing fields are named and the exit code is 3: a block without a
  complete manifest is not evidence. Home paths/usernames are anonymised.
- `summarise.py --block A=a1.csv --block B=b1.csv --block B=b2.csv
  --block A=a2.csv ...` — pools **raw** title intervals across ABBA
  blocks (window percentiles are refused: they cannot be pooled).
  Nearest-rank p50/p95/p99/p99.9, worst-k 1%/0.1% lows plus
  `1000/p99(.9)`, mean title fps (`n/Σt`), longest, %>50 ms,
  %>2×median, |Δ| median/p95, n/k printed. Segment column excludes
  menu/load/transition. Optional covariate columns (`audio_dry`,
  `dropped_indirect`, `dropped_draws`, `vram_over_mb`, `shared_mb`,
  `draws`) feed the §9 hard fails and the >2% draws-mismatch discard.
  `--stream shown` reports shown/generated pacing only (`<8 ms`/`>25 ms`
  shares) and never issues a lows verdict — the three clocks are never
  pooled. `--manifest` validates manifests first; `--iq PASS|FAIL`
  folds in the screenshot gate.
- `screenshot_diff.py A.png B.png [--aa-a .. --aa-b ..] [--expect-exact]`
  — stdlib PNG decoder (colour types 0/2/3/4/6, bit depths 1–16,
  non-interlaced; PPM/PGM too). Exact file/pixel hashes, % pixels
  >1/255 and >8/255, max channel diff, exposure (mean luminance) delta.
  Hard fail: >0.1% pixels >8/255 beyond the A/A floor, exposure shift
  >1%, or any dimension change. `--expect-exact` for pure
  CPU/bookkeeping patches. Interlaced PNGs need optional Pillow
  (`pip install Pillow`) or a non-interlaced re-save.

## Sample counts and verdicts (§§3/9)

- p99/1%-low claim: n≥3,000 title frames per condition **and** ≥8 ABBA
  blocks (2 sessions). p99.9/0.1% claim: n≥30,000 and ≥16 blocks.
  Below that the verdict is `SCREENING` (exit 2; `--screening-ok` → 0)
  and every 0.1% number is labelled as such.
- PASS needs p99 ≥5% and ≥2 ms better with the block-bootstrap 95% CI
  (whole blocks resampled, never frames; no t-tests) excluding 0, and
  p95 ≥3% and ≥1.5 ms better.
- Hard fails regardless of fps: p99/p95 >2% worse, claim-grade p99.9
  >5% worse, new >250 ms gameplay frames, any audio-dry / dropped-
  indirect / VRAM-over-budget / shared-MB increase, draws mismatch
  >2%, IQ gate FAIL. p50 >1% worse → `INVESTIGATE`.
- Exit codes: 0 PASS, 1 FAIL/INVESTIGATE, 2 SCREENING, 3 invalid
  input / manifest / ABBA order.

## Tests

Synthetic only (generated distributions and PNGs, no captures):

```
cd tools/ab_automation && python3 -m unittest test_ab_automation -v
```

### Evidence required for a title-performance claim

Use the GPU's actual **title** clock (`title_frame_ms`), one independent
gameplay-tagged capture per ABBA block. A generic/present interval is not a
title interval, even with frame generation off. Use `--stream shown` for
present pacing. Include per-frame draws, dropped draws, dropped indirect,
audio dry blocks, VRAM used/over budget and shared-memory telemetry; do not
fill missing measurements with invented zeroes.

On the same route, save JSON from `tools/iq_gate.py pair-dir ... --json`
(with A, AA and B captures) and `tools/iq_gate.py burst A_DIR B_DIR --json`
(with at least two A/B frames, canonical arm-specific names and matched
sequences). Create/finalise **each** block manifest with `--intervals CSV`
and two `--iq-report PATH` options pointing at those reports. Give
`summarise.py` one `--manifest` per block in order and both
`--iq-report` paths. Match GPU, driver, fixed settings, cache state, capture
policy, route and environment across arms. For this strict mode, compare
two builds under the same environment. An isolated switch treatment that
changes environment is screening-only until a controlled manifest policy
for that switch is agreed. Missing evidence returns SCREENING, not PASS;
`--screening-ok` cannot override missing evidence. `--iq PASS` alone is not
a substitute. Treat the sampled IQ gate as one check: verify hardware,
route, build/capture provenance, title/present IDs and inventory yourself.
Screenshots cannot rule out stale frames or flashes between sample times.

The summariser accepts only v4 IQ receipts with the recorded standard gate
(or strictly tighter thresholds). It checks the A/A floor, per-frame metrics,
declared flags and exposure again rather than trusting a PASS label. Relaxed
custom thresholds remain useful for exploration, not a performance claim;
recreate old/unversioned reports rather than editing them. Receipts bind
recorded measurements and policy, not the photographer, hardware or provenance.

A claim must match canonical **route, tier and full output dimensions** in
both IQ receipts. Use `capture_manifest.py create --output-size 1920x1080`
if `--display` is not in WxH or WxH@Hz form. A burst needs at least two
distinct frames for each marker, not two unrelated single screenshots.
Fewer than 1,000 block-bootstrap resamples are screening only. Neither the
sampled images nor the resampling count independently proves visual parity
or excludes hitches between the observed frames.
