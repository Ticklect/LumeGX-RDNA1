# Screenshot IQ gate — proving no image-quality sacrifice

`tools/iq_gate.py` (Python 3, standard library only) is the regression
proof for the project's hard rule: **no fps win bought with image
quality, and RDNA1 support first.** A patch that fails this gate is an
IQ tradeoff whatever the frame times did. It implements the screenshot
gate from the A/B checklist (§6) so the verdict is a number, not an
eyeball.

## Capture protocol (do this before reading any fps win)

1. Separate runs from timing runs — capture perturbs frame times.
2. Full-resolution **lossless PNG, pre-overlay**, fixed camera/marker:
   `static-look` plus one marker per route used (street,
   interior/mirror, drive texture-detail anchor, HUD/text crop).
3. Capture three arms per marker: `A` (baseline), `AA` (same build,
   second run — the nondeterminism floor from streaming residency,
   exposure history, MVFG tie-breaks), `B` (patched). Thresholds are
   **relative to the A/A floor, never assumed zero**.
4. Same settings, route, cache state and render/output size in every
   arm. A dimension mismatch is itself a hard fail — the tool refuses
   to rescale, because rescaling would hide exactly the regression
   being gated.
5. Temporal/flicker risk (pacer, probe/history work): capture a short
   burst at one marker per arm and use `burst` mode.

## Naming

Canonical: `<arm>__<route>__<marker>__<tier>__<seq>.png`

```
A__static-look__night-street__tierA__01.png
AA__static-look__night-street__tierA__01.png
B__static-look__night-street__tierA__01.png
B__drive-stream__texture-anchor__tierB__01.png
```

- arm: `A` | `B` | `AA`; route: `street-heavy`, `drive-stream`,
  `interior`, `cut-load`, `static-look`; tier: `tierA` (6 GB class),
  `tierB` (8 GB class), `tierC` (crossed/optional).
- marker: lowercase slug naming the fixed camera view.
- Generate names with the tool so they always parse:
  `python3 tools/iq_gate.py name --arm B --route interior --marker mirror --tier tierA`
- The older checklist form `A-<marker>.png` / `B-<marker>.png` /
  `AA-<marker>.png` is also accepted by `pair-dir`.

Session folder layout follows the checklist §10 (`iq/` subfolder);
nothing renamed after the fact.

## Manifest

A capture without a manifest is not evidence. One `manifest.json` per
arm/block, validated by the tool (missing field ⇒ non-zero exit naming
it):

```sh
python3 tools/iq_gate.py manifest --template > manifest.json   # fill it in
python3 tools/iq_gate.py manifest manifest.json
```

Required: build version/git hash/binary SHA-256, GPU + driver, CPU,
RAM, display mode + refresh, tier, **full settings dump** (texture
level, LOD, shadow, ambient at minimum — not just changed ones),
every `LARP_*` env gate, upscaler kind, render and output size, FG
kind/multiplier, fps cap, route, all four cache states
(`cold|warm`: shader/pipeline, dstorage, OS file, in-session),
capture switches, start time, arm. Redact home/game paths and
usernames before sharing; never include title memory contents.

## Running the gate

```sh
# One marker, with A/A floor, texture crop + HUD regions, diff image
python3 tools/iq_gate.py compare iq/A__static-look__night-street__tierA__01.png \
    iq/B__static-look__night-street__tierA__01.png \
    --aa iq/AA__static-look__night-street__tierA__01.png \
    --region texture:800,300,320,320 --region hud:0,980,480,100 \
    --grid 4x3 --diff-out iq/diff-night-street.ppm

# Whole iq/ folder at once (A/B/AA grouped by name)
python3 tools/iq_gate.py pair-dir iq/

# Temporal burst (same-named frames in two folders)
python3 tools/iq_gate.py burst iq/burst-A iq/burst-B

# Machine-readable report for the summary file
python3 tools/iq_gate.py pair-dir iq/ --json > iq/iq-report.json
```

Exit codes: `0` pass, `1` IQ fail, `2` input/usage error — usable as a
script gate before any fps table is read.

Single-pair `compare` reports pixel hashes and an exact-match flag; directory
receipts include per-marker metrics and exact-match flags, not source-image hashes.
The metrics include % pixels differing
by >1/255, >8/255 and a configurable threshold, max channel diff,
mean |diff|, PSNR, mean luminance A/B and % exposure shift, mean RGB,
bounding box of >8/255 pixels, and the same per named region / grid
cell (worst cells first, so a local regression can't hide in a passing
full frame). Named regions are judged as well as the full frame.

## Thresholds (defaults = checklist hard fail)

| Check | Default | Flag |
|---|---|---|
| Excess % pixels >8/255 over A/A floor | > 0.1 pp fails | `--max-excess-gt8` |
| Excess % pixels >1/255 over A/A floor | off | `--max-excess-gt1` |
| Mean luminance / exposure shift | > ±1% fails | `--max-exposure` |
| Exact-hash class | off | `--exact` |

- **Exact-hash class** (`--exact`): pure CPU/bookkeeping patches and
  bit-identical-by-construction GPU work. Any diff beyond the A/A
  floor is a bug, not a tradeoff. Use it for those patches; a pass at
  the loose thresholds is not proof for them.
- Deliberate setting-change patches (fresh defaults, upscaler
  correction) are the exception: the setting change *is* the subject.
  Gate them at their chosen settings and never compare their fps
  against a different render scale as if it were a perf fix.
- Still judged by eye/manifest alongside the numbers (the tool cannot
  see these): coarser mip at the same marker, stream levels-below
  increase, pop-in/black textures, sharpness. Record the verdict in
  `iq-notes.txt` next to the report.

## Formats and limits

PNG (8/16-bit grey, grey+alpha, RGB, RGBA, palette; non-interlaced),
PPM/PGM, uncompressed 24/32-bit BMP. Alpha ignored unless
`--include-alpha` (screenshots are opaque; alpha often carries
unrelated data). 16-bit input is reduced to 8-bit display metrics; these
cannot certify exact 16-bit equality. An exact gate must refuse that input. Pure
Python: a 1440p pair takes a few seconds — fine for a gate, and it
keeps the tool dependency-free on any test machine.

Self-tests on synthetic images: `python3 tools/test_iq_gate.py`.
