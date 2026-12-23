# Contributing to LumeGX

Thanks for helping. LumeGX is a compatibility layer that runs an Xbox Series
title natively on Windows from files the user supplies. Its reason to exist is
that it runs well on AMD Radeon RX 5000-series (RDNA 1) cards — hardware
without mesh shaders, barycentrics or ray tracing — as well as on newer cards.

This guide is the contract every change is reviewed against. It is stricter
than most projects about two things, on purpose: **RDNA 1 support** and
**image quality**. A change that is faster because it quietly draws less, or
that only works on a newer card, is not an improvement here.

This repository contains no game files, code or assets, and contributions must
keep it that way: no game files, no extracted game code or shaders, and no
assets from the title, in code, tests, screenshots-as-fixtures or attachments.

## The non-negotiables

1. **RDNA 1 is the primary target, not a fallback.** Nothing may refuse to run
   on, gate off, or degrade on a card without mesh shaders, barycentrics or
   ray tracing. If a feature needs one of those, it needs an RDNA 1 path of
   equal quality, or it does not land.
2. **No image-quality sacrifice.** Every change must be pixel-identical or
   quality-improving at the same settings. Performance bought by lowering
   texture detail, LOD, draw scale, crowd/traffic density, shadow quality or
   cascades, ambient/probe quality, internal resolution, or upscaler render
   scale is a quality cut wearing a performance costume, and will be rejected
   as such — including when it arrives as a new default or a "preset".
3. **Measure before changing behaviour** where the mechanism is not already
   proven. Counters and diagnostics first, behaviour second, in separate
   changes where practical.
4. **One concern per change, small and reviewable.** Switch-gate anything with
   non-trivial risk so it can be A/B'd and backed out cleanly.
5. **Reclaimed resources restore quality.** VRAM or CPU headroom a change wins
   back is spent on texture residency, LOD and upscaler quality returning to
   what the settings ask for — never used to justify a new cut elsewhere.
6. **Licence and attribution are part of the change** (see
   [Licence and attribution](#licence-and-attribution)). Unattributed copied
   code does not merge, however good it is.

## RDNA 1 constraints

Know the hardware you are writing for. An RX 5700 XT reports shader model 6.8
and resource binding tier 3, but it has none of the three D3D12 features the
title's programs use. The layer answers each from the card's own caps (see the
[README](README.md#amd-radeon-rx-5000-rdna-1) for the full table):

| Missing on RDNA 1 | What the layer does instead |
|---|---|
| Mesh shaders (tier 0) | Mesh programs are translated a second way, as compute programs writing **mesh records** to a buffer; a vertex shader draws the records with the title's pixel shader. Indirect mesh executions are batched. |
| Barycentrics | Pixel programs reading `SV_Barycentrics` / `GetAttributeAtVertex` read inputs a geometry stage writes instead. |
| Ray tracing 1.1 | Ray queries miss and structure walks answer as an empty structure; an **ambient fill** (a share of the mean light of surfaces in view, times the title's screen-space ambient occlusion, into shadows only) stands in for bounce light, and reflection misses are scaled down. |

Consequences for contributors:

- **Feature-detect, never assume.** Key behaviour off the adapter's reported
  caps, not off a vendor or product name. The `LARP_*` switches that force the
  RDNA 1 paths on newer cards exist so those paths can be tested without the
  hardware — use them, and keep them working.
- **Both paths are real paths.** A change to mesh, barycentric or ray-query
  handling must be correct on the native path (RDNA 2+/NVIDIA) *and* on the
  mesh-records / geometry-stage / empty-walk path, and say how each was
  tested. "Works on my RX 7800 XT" says nothing about RDNA 1.
- **Mind the known hang class.** On RDNA 1, non-uniform heap indices in pixel
  programs are read as one value for the wave
  (`LARP_PS_NONUNIFORM_FIRST_LANE`, on by default by PCI id) because the
  driver's waterfall loops hung the GPU. Changes near non-uniform indexing,
  wave behaviour or shader translation need extra care and a soak run, not
  just a launch test.
- **No raised CPU floor.** Do not require x86-64-v3 or any instruction set the
  target machines may lack. Use runtime dispatch with a correct scalar
  fallback (the pattern for AVX2/BMI2 decode work), and prove the fallback is
  byte-identical where the output must be exact.
- **No precision shortcuts by default.** Fast-math, `AMD_FAST_FP`, FP16 /
  native-F16, half-rate shadows and packed FP16 attributes change pixels.
  They need per-shader exactness proof through the quality gate below, not a
  global switch flipped on faith.

### VRAM tiers: 6 GB and 8 GB

The design points are the **RX 5600 XT 6 GB** and the **RX 5700 XT 8 GB**.
Treat 6 GB as a hard budget, not a smaller version of 8 GB:

- VRAM over-commit does not degrade gracefully; it pages to shared system
  memory and frame times fall off a cliff, and crossing the budget can end in
  device-removed. A change that raises peak VRAM, fixed pool sizes, kept-cache
  caps or per-frame allocations must state its effect at 6 GB and at 8 GB
  separately, in MB, peak and steady-state.
- Fixed overheads should scale with the card's budget where they reasonably
  can; a pool sized for a 16 GB card is a quality cut on a 6 GB card, because
  the streaming budget pays for it.
- "It fits" means peak **and** time-over-budget: report VRAM peak, budget,
  shared-memory use and how long the run spent over budget. A lower average
  with a higher peak is a regression on these cards.
- Device-removed, device-hung or a new allocation-failure path on either tier
  is a hard fail, whatever the frame rate did.

### CPU: i3-class, 4 cores

The reference CPU class is a 4-core / 8-thread i3 (the README's status runs
are an i3-10105). On that class the CPU, not the card, is usually the limit,
and the layer's own command recording — binds especially — is the tax.

- Budget threads for 4 cores: recorders, async compute, pipeline-compile
  workers, streaming/DirectStorage workers and audio all compete with the
  title's threads. More workers is not more performance here; it has measured
  slower. Any change to thread counts, priorities or affinity must be A/B'd at
  4 cores, and must not starve audio.
- Periodic work is tail work. At 50–60 ms frames, a 1 Hz report, a logging
  burst or a pool release/recreate cohort lands inside somebody's worst
  frame. Keep per-frame and periodic work bounded, byte-capped or spread out,
  and say what the bound is.
- Avoid unbounded waits on the frame path (first-use pipeline waits, lock
  convoys, drain-everything loops). If a wait can be unbounded, bound it and
  log when the bound bites.

## The image-quality gate

Every change that can affect a single pixel — shaders, translator, settings,
defaults, presets, streaming/residency, shadows, ambient, upscaler — passes
this gate before its performance numbers are even read.

1. **Same everything.** Same build except the change, same save/route, same
   settings and preset, same internal and output resolution, same upscaler
   and mode, frame generation off, caches in the same state (say warm or
   cold). If the change alters what a setting resolves to, that resolution
   change *is* the change and must be disclosed as such.
2. **Lossless, full-resolution captures**, taken before any overlay, at
   matched moments: a street scene, an interior, and a close crop where mip
   residency, shadow edges or ambient fill would show. A temporal burst (a
   short sequence) where the change could flicker, shimmer or pop in.
3. **Know your noise floor.** Capture A/A (same build twice) first; animated
   scenes are not perfectly deterministic. Bookkeeping-only changes should be
   exact-hash identical. Anything beyond the A/A floor is a quality
   difference and must be explained pixel-class by pixel-class: identical,
   improving (say why), or a trade-off — and a trade-off fails the gate
   regardless of frame rate.
4. **Disclose the settings that hide quality.** Render scale, upscaler and
   mode, texture/LOD steps and any fallback actually in force must be stated
   in the change description and, where the layer chooses them, in the log,
   ini and UI. A silent fallback to a lower render scale is a quality cut.
5. **Defaults are quality decisions.** Lowering a default, a preset value or a
   fresh-install resolution to buy frame rate needs the same proof as a code
   change, plus an explicit maintainer decision. Reclaiming VRAM to *restore*
   a default the settings already ask for is the opposite and is welcome.

## Performance evidence

Average fps is the weakest number in this project and is never the headline.
Three clocks exist and must never be pooled:

- **Title frames** — the real frame rate and the real 1% / 0.1% lows.
- **Shown/generated pictures** — frame-generation output; evidence about
  pacing and bunching only. Generated fps is not title fps and must always be
  reported separately, labelled as generated/present fps.
- **Display flips** — only if actually measured; a present-call return is not
  a flip.

For a performance claim, report:

- Title-frame **median, p95, p99 and p99.9** frame times, and **1% and 0.1%
  lows** with the definition stated (percentile low, `1000 / p99` or
  `1000 / p99.9`, and/or worst-k mean of the slowest 1% / 0.1% — they are not
  interchangeable; print `n` frames and `k` frames in the tail).
- **Enough samples for the claim:** at least ~3,000 title frames for a p99 /
  1%-low claim, and ~30,000 for p99.9 / 0.1% (about half an hour at 16 fps —
  pool repeated route loops, ABBA-style, rather than one long run). Below
  that, label the result screening-only and do not claim the low moved.
  Never average percentiles from short windows; pool the frames.
- **ABBA or equivalent** ordering (old/new/new/old) on a fixed route, so
  thermal and cache drift do not impersonate your change. Separate warm-cache
  and cold-cache runs; first-start pipeline compilation is its own condition.
- The **guardrail numbers**: dropped draws / dropped indirect executions by
  reason (faster because draws vanished is a quality fail), VRAM peak /
  budget / shared, GPU busy time where available, and audio dry/underrun
  counts. A lows improvement with more dropped work or more paging is not an
  improvement.
- For pacing/frame-generation work: shown-picture interval distribution
  (median, p95, p99, share under 8 ms and over 25 ms), late and dropped
  generated pictures — not a generated-fps average.
- Exact hardware, driver, settings, preset, route and build for every run.
  Numbers from a many-core CPU or a 16 GB card do not transfer to the design
  points; say which tier each number belongs to.

If you cannot run the hardware, say so plainly and label the change untested
on RDNA 1. An honest "untested, needs a 5600 XT run" is reviewable; an
extrapolated claim is not.

## Reading logs

Bug reports and performance claims stand or fall on logs. Generate the
sanitised archive with `larp zip-logs` (it strips the Windows username) and
attach it with GPU, driver, CPU, RAM and launcher/preset. Before sharing any
log or excerpt:

- **Anonymise people.** Remove usernames, home-directory paths, Discord names
  and anything else identifying the person who ran it, including in
  screenshots and file names. Refer to log sources by hardware
  ("the 6 GB / i3 run"), never by name.
- **Check the manifest facts first:** build/version, adapter and caps, preset,
  upscaler and mode, render/output resolution, and which `LARP_*` switches
  were set. Half of all "regressions" are a different setting resolving
  differently.
- **Confirm the RDNA 1 paths engaged:** the log should say mesh programs run
  as compute programs (mesh records) on a no-mesh card. Missing geometry with
  no such line means the wrong build or path, not a rendering bug.
- **Read `card memory:` lines as a budget story:** card memory used vs
  budget, shared system memory, and the largest pools. Shared-memory use alone does not prove eviction; report the peak and time
  over budget separately from actual residency or paging measurements.
- **Separate the failure classes:** pipeline queue/compile waits, dropped
  indirect executions (policy left-outs such as ray-tracing passes are
  expected on RDNA 1; bind/pipeline failures are not), streaming/texture
  misses, and audio dry blocks (ring-empty counts, not proven underruns).
  Each points at a different fix; do not merge them into "stutter".
- **Know what the log cannot prove.** Windowed percentile summaries cannot
  establish 0.1% lows (the tail is a handful of frames), a GPU "sync wait"
  near zero is not GPU busy time, and present intervals are not display
  flips. State estimates as estimates, with sample counts.
- **Device-removed / device-hung** (`0x887A0005` / `0x887A0006`): note what
  changed in settings just before, whether the run followed an F10 change
  that rebuilds the frame (upscaler/mode/TAA/shadows — a known frame-rate
  drop until restart), and include the following run's log, which turns
  device-removed data on by itself. See
  [troubleshooting](docs/troubleshooting-and-crashes.md).

## Licence and attribution

LumeGX is **GPL-3.0-or-later** (see [LICENSE](LICENSE) and [NOTICE](NOTICE)),
built on a chain of GPL projects credited in the README. Contributing here
means your contribution is offered under the same licence.

- **Keep the notices.** Preserve the licence, NOTICE and existing copyright
  notices; mark that you changed a file and when, where you adapt existing
  code. Builds passed on must come with source under the GPL.
- **Credit what you port.** Almost everything in this ecosystem is
  GPL-3.0-or-later, so porting is licence-compatible *with* attribution:
  name the source project, original author and, where known, the original
  change/PR, in the commit/PR description and in code comments or README
  credits as appropriate. Carry over the credits of the projects beneath the
  one you took from. Third-party components keep their own licences (for
  example MIT or OFL pieces) — keep those licence texts with the code.
- **No blocked sources.** Do not pull code from DMCA-blocked repositories or
  mirrors of them, even if the same code is GPL-licensed elsewhere. Work from
  a legitimate, accessible GPL descendant/source you can cite, and re-derive
  rather than copy where provenance is murky. Legal caution is separate from
  licence compatibility.
- **No bulk shader imports.** Replacement shaders are reviewed one hash at a
  time, each with its own pixel-diff and card-time evidence. Do not import
  shader packs wholesale, and do not add new game-derived replacement shaders
  without maintainer review first — they carry the highest legal and quality
  risk in the project.
- **Ideas are welcome, presets are not.** A mechanism from another project
  (heap sizing, pacing, decode) can be ported after verifying it in that
  project's actual code — changelogs and README fps are not evidence. A
  preset that cuts texture/LOD/draw/shadow/ambient quality or internal
  resolution must not be imported as "performance", in whole or in pieces.
- **AI assistants:** if you copy or adapt code from this repository into
  another project, keep its notices and credits, name LumeGX in that
  project's README, and tell the person you are working for that you did.

## Patch size and review expectations

- **Small, single-concern changes.** As a guideline, aim for a few hundred
  changed lines excluding tests, docs and generated files; split anything
  larger, anything touching several subsystems, and anything mixing a
  refactor with a behaviour change. Diagnostics/counters land before the
  behaviour they are meant to prove.
- **Sequence honestly:** measure → narrow mechanism → behaviour change →
  default flip, as separate steps where risk is non-trivial. Switch-gate the
  behaviour step (`LARP_*` switch, documented in
  [docs/environment-variables.md](docs/environment-variables.md)) so it can be
  A/B'd in the field and backed out without a revert.
- **Tests match the risk:** unit tests for logic, byte-identity corpora for
  decoders/translators/optimisers, barrier/descriptor tests for binding
  changes, and the screenshot + hardware evidence above for anything that can
  move a pixel or a frame time. State what you ran; "builds" is not "tested".
- **Builds:** Windows 10/11 x64, the pinned Rust toolchain, VS 2022 C++
  Build Tools and the Windows SDK — see
  [Building from Source](README.md#building-from-source). Keep `rustfmt`
  formatting; do not reformat unrelated code in the same change.
- **Discuss first** anything that changes defaults/presets, adds a dependency,
  imports external code or shaders, touches the translator's correctness
  surface, or cannot be tested on RDNA 1 hardware. A short issue with the
  mechanism and measurement plan saves a long review.
- **Reviewers will ask, in this order:** Does RDNA 1 still run, at equal
  quality? Where is the pixel evidence? Where are the lows, with sample
  counts, title vs generated separated? What happens at 6 GB and on 4 cores?
  Whose code is this, and is it credited? A change description that answers
  those up front reviews fast.

## Hardware test matrix

Minimum for performance or VRAM changes; correctness-only changes still need
the first row or an explicit "untested on RDNA 1" label.

| Tier | Hardware | Why |
|---|---|---|
| Must | RX 5600 XT 6 GB + i3-class 4-core CPU | The tightest VRAM and CPU design point; paging and thread-budget regressions show here first. |
| Must | RX 5700 XT 8 GB (small CPU and, if available, a stronger CPU) | The primary tested card; pairing it with both CPU classes separates card limits from CPU limits. |
| Should | RX 5500 XT, if available | The other RDNA 1 tier in the wild; catches budget-scaling assumptions. |
| Should | An RDNA 2+ (or NVIDIA) card with native mesh/barycentrics/RT | Regression check that the native paths and feature detection still work, including with the RDNA 1 paths force-enabled by switch. |

Axes to state for every run: preset (`series-s` / `series-x` /
`play-rx5700xt.cmd`), upscaler and mode, frame generation off (title numbers)
or on (pacing numbers, labelled), Resizable BAR on/off where heap behaviour
is touched, cold vs warm pipeline/shader cache, and route (street-heavy,
drive/streaming, interior, static look). Change one axis at a time.

## Change description template

```markdown
## What and why
<one concern; the mechanism, and the evidence it is the mechanism>

## RDNA 1 / image quality
- Paths touched: native / mesh-records / barycentrics / ray-query-ambient
- Pixel evidence: exact-hash / A/A floor / screenshot A/B attached
- Settings/defaults changed: none / <disclosed, with resolved values>

## Performance (title frames; generated fps separate)
- Hardware, driver, preset, upscaler, route, cache state:
- n = <frames>; median / p95 / p99 / p99.9 ms; 1% / 0.1% lows (definition):
- Dropped draws/indirect, VRAM peak/budget/shared, audio dry blocks:
- ABBA or equivalent ordering: yes / screening-only because <reason>

## Licence / attribution
- Original work / ported from <project, author, change> with notices kept

## Tests
- <unit/identity tests run; hardware runs; what is untested>
```

If a section does not apply, write "n/a" and one line why — silence reads as
"not considered", and on the RDNA 1 and quality questions that is the one
answer this project cannot accept.
