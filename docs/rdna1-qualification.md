# Qualifying 1.0.11 on RDNA1: title frames, memory pressure, cold hitches

**Status: screening, not an FPS/VRAM claim.** Based on the supplied last-ten-minute
summaries, not a reanalysis of raw traces: stock/candidate reported median local
usage 7,068.5/6,114.5 MB, over-budget samples 60/60 vs 0/58, and 5k–7k draw
windows 25.83/28.39 FPS. That is 954 MB lower usage at those samples and +2.56
FPS (+9.9%) in that selected band, not necessarily lower peak memory or +9.9%
for the game. CPU preparation moved only 4.12→4.03 ms; the share of intervals
over 50 ms **worsened** 0.53%→1.54% (+1.01 percentage points). Stock was warm,
candidate cold; texture selection differed (two versus one levels below the
title); candidate crowd/traffic was 65/75, stock unknown. No causal attribution
or stable 30 claim. Lower texture reduction could mean *higher* texture
fidelity, but the arms are not equivalent.

## Reproducible runs (desktop only when the owner chooses; no cloud GPU simulation)

1. Keep the same driver, GPU, power profile, resolution, refresh, display mode,
   FG **off**, internal scale/upscaler/sharpening, render path, lighting, geometry,
   texture detail, crowd/traffic, cap, language, save and camera route. Record
   both executable hashes, compiler/build flags, driver and GPU. Take an
   independent copy of the same save per block, never edit the user's only save.
   Verify **actual effective values**, not just identical preset names:
   "Auto" deciding differently is a mismatch. Keep time-aligned runtime mip
   changes and input/render/output dimensions. If stock lacks a readback mark it
   unknown; do not impute it. Apply a report-only instrumentation build to both
   arms when necessary; verify it against uninstrumented stock separately.
2. Separate cold-start and steady gameplay campaigns. For cold tests restore a
   disposable identical starting snapshot for each block, including application
   PSO/shader, DirectStorage and in-session cache. Document OS/driver cache state;
   if a layer cannot be controlled, label it unknown, not cold. Never delete a
   player's global caches. Do not share a ready cache across incompatible binaries.
   For warm tests, prime each *own* binary/cache with the same route until no
   meaningful new first-use work; rewind the save and run the measured route.
   Cases: cold first turn/load, warm central-town stationary encounter, dense drive,
   loading/exit transition, separate 30+ minute memory/recovery soak. Do not
   remove real in-game freezes after observing their length.
3. Pre-register timed start/end landmarks and a fixed path/camera. Use ABBA then
   BAAB or other counterbalanced sessions separately for each cache/route stratum.
   Preserve every run, exclude only named non-gameplay segments; don't drop a
   slow seed, trim to the final 10 minutes post hoc, or use only a favourable
   draw bin. Report all gameplay and pre-agreed bands with window/frame counts,
   total seconds and draw distribution. A band alone does not match scene work.
   >=3,000 actual gameplay frames/arm and >=8 blocks for p99; >=30,000/arm and
   >=16 for p99.9. Use the block as the comparison unit, not independent frames.
4. Record actual title intervals. Native reviewed binary:
   `LARP_DIAG_CSV=<unique>.csv`, `LARP_DIAG_SAMPLE=1`, same tracing options in
   each arm, keep its matching `play.log`:
   `python tools/log_report.py play.log block.csv --json`. Native interval_us is
   per title-present, not generated pictures; the first zero interval is startup.
   A non-unit sample accumulates event counts but only keeps that sampled frame's
   interval. Flight capture is triggered by hitches, not a session. The released
   stock 639af72 tree has no larp-core diag CSV hook; a common coprocess input or
   identical measurement hook with provenance is needed for strict A/B. The stock
   and candidate `LARP_STUTTER` TSVs can screen title pacing, but the writer itself
   drops gaps >=5 seconds (stutter.rs::Frames::frame); collect a full clock to
   qualify long pauses. Never rename a shown/generated interval as title_frame_ms.
5. Retain all warnings/errors, startup cache-hit counts, compiler queue depth
   and durations, actual drops (including indirect), shader-fallback and OOM
   events, audio dry, local used/budget and non-local/shared usage with timestamps.
   Report exact counts rather than rounded per-frame release summaries; a printed
   "0/frame" can hide infrequent omissions. Coarse 10-second DXGI samples can
   report pressure prevalence, not per-frame peak residency, eviction or disk paging.
   Never duplicate or set missing samples to zero to satisfy a manifest. Mark the
   campaign SCREENING if either arm lacks aligned critical data. Different
   capture settings or dropped tail rows mean coverage differs; record it.
6. Each scene: average = frame count / total title time, p50/95/99/99.9 ms, 1%
   and 0.1% worst-k lows (not 1000/p99), shares >33.33 and >50 ms, >250ms and
   maximum, longest successive missed 33.33ms budgets, actual draw/drop counts.
   Report warm and cold independently and both peak and median sampled local usage,
   budget overages, shared use and actual OOMs. Compare marker-aligned full-size
   screenshots plus sequences during transitions, police arrivals, texture streaming
   and shadow changes. Calibrate A/A variability before A/B; inspect silhouettes,
   reflection/lighting flicker, temporal pop, transparent edges, shadows and HUD.
   Differences above A/A, unexpected dropped draws, hanging/audio/graphics errors,
   or a persistent >50ms-tail regression block promotion despite higher average.
   Use tools/ab_automation for the route-specific bound hash, report and IQ gates.
   Increase confidence on 5700 XT 8GB **and separately** on a 5600 XT 6GB; passing
   compilation/tests or an 8GB bench does not qualify a 6GB card.

## What to test first

- **First-use PSOs.** Capture actual required/leavable classification, left/deferred
  draws, per-run cache-hit state, shader set, per-wait latency and overlapping
  title-frame/queue timestamps. The ~82.016 s leavable-class figure is a
  cumulative **sum of per-request times** (pipeline/make.rs::note_cold_wait);
  multiple threads can overlap. The separate 10 s wait lines reset after each
  report and can omit the tail (count_in_play). Subtract aligned boundaries;
  do not add cumulative snapshots, combine the two metrics, or convert their
  sum (87.454 vs 6.635 s over unequal runs) into possible FPS. Compare cold
  A/A against cold A/B; require fewer host waits without more missing draws or
  visible late appearance. "Leavable" in scheduler code is not approval to omit.
- **CPU submission.** CPU preparation is measured submission work divided by
  frames (host.rs::frame), and printed GPU time is CPU waiting, not GPU-busy
  time. To explain +2.56 FPS would require roughly 3.49 ms/frame at those rates
  (illustrative reciprocals, not measured paired frame times); 0.09 ms of prep
  alone is insufficient. Match GPU timestamped passes/queue overlap and
  recording/submit CPU waits to title-frame boundaries. Don't sum parallel
  threads or queues then declare a critical path.
- **Residency.** Plot time series of used vs dynamic budget, non-local usage,
  queue/present hitches, texture residency and effective mips. Require comparable
  content and no hidden reductions, not merely a better ratio. No physical
  memory gain or visual parity claim without matching hardware data.
