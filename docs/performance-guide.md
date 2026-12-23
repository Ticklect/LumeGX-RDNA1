# Performance guide: reading FPS, lows and VRAM in the log

This guide explains the performance lines LumeGX already writes to
`play.log`, what each number can and cannot prove, and what healthy and
unhealthy patterns have actually looked like on RDNA1 cards (RX 5600 XT
6 GB and RX 5700 XT 8 GB). It is a reading guide, not a benchmark table:
every range below comes from anonymised community logs, is labelled with
the settings that produced it, and must not be quoted as "what your card
should get" without those settings. Where a number is a model estimate
rather than a direct measurement, it says so.

Two rules govern everything below:

1. **Never pool the three clocks.** Title frames, shown/generated
   pictures, and display flips are different things. The log measures the
   first two (at present-call return, not at scanout); it does not
   measure display flips at all.
2. **A higher FPS bought by cutting quality is not an optimisation.**
   Texture detail, LOD scale, draw/crowd/traffic scale, internal
   resolution and console mode all move FPS. Compare runs only at equal
   settings, and treat "FPS went up because quality went down" as a
   trade, not a fix.

## 1. The lines, exactly as written

Log lines carry a timestamp and module prefix
(`... INFO larp_gpu::host:`); the text after that is what matters.
Optional suffixes (depth twins, exposure, shadow slots) appear only when
those features are on. Example values below are anonymised real medians
assembled to show each line's shape; they are not all from one window.

### 1.1 Title frame line (every ~5 s)

```text
16.1 fps, 62.0 ms/frame (11.4 ms preparing: copies 0.1 ms 0.3 MB;
0.0 ms on the GPU; 0.3 ms copying back 0.4 MB), 6241 draws/frame;
dropped per frame: 5 without a host pipeline (0 being made),
614 indirect executions
```

This is the **title** clock: frames the game itself produced and
presented. `fps` is title frames divided by the window length (at least
5 s); `ms/frame` is its inverse. Frame generation does not inflate this
number. The window title/caption shows the same title fps.

- `ms preparing` — CPU time in submission preparation, averaged per
  title frame (title-memory copies, texture detiling and related work;
  the `copies` part is only the named copy component, so
  `preparing − copies` is real but unattributed in a release log).
- `ms on the GPU` — time the layer spent **waiting** for the GPU on the
  synchronous submission path. It is not GPU-busy time. On the
  sent-ahead path nothing is added here, so `0.0 ms on the GPU` in
  RDNA1 logs means "no synchronous wait was charged", **not** "the GPU
  was idle" and not "the frame was CPU-bound". Do not split a frame into
  CPU vs GPU shares from this line.
- `ms copying back` — shader-written ranges compared and copied back
  into title memory, per frame. Separate from `preparing`.
- `draws/frame` — draws recorded on the host GPU per title frame. This
  is the practical scene-load discriminator: menu/loading windows sit
  at the frame cap with tens of draws, gameplay windows have thousands.
  **Only compare FPS between windows of similar draws/frame**, and never
  average menu and gameplay windows together — that produces a
  meaningless median (in one 6 GB log, 19.7 fps overall vs 16.1 fps
  gameplay-only).
- `dropped per frame: N without a host pipeline (M being made)` — draws
  and dispatches recorded but not run because no host pipeline exists
  (usually a deliberately left-out shader, see §6), and `M` is a
  snapshot of host pipelines still queued to be made at report time
  (see §7). It is a queue depth, not a rate.
- `N indirect executions` — dropped indirect executions per frame
  (see §6). Despite the short label, this is a *dropped* count.

### 1.2 Present-interval line (every ~5 s)

```text
times between title presents over 85 intervals (nearest-rank percentiles, this
window only; lows need a pooled capture): shortest …, median 60.1,
95th percentile 107.1, 99th …, longest …; change from one to
the next: median 25.9 ms, 95th percentile …, largest …;
66 over 50 ms
```

Title presents again, but as a distribution: the interval is measured
where each present call **returned**, not when the picture reached the
screen. `median` is the typical frame; the 95th/99th percentiles are
the slow shoulder; `change from one to the next` is frame-to-frame
judder (the title moves its world by the previous frame's duration, so
uneven intervals are uneven motion even at the same average FPS);
`over 50 ms` counts presents slower than 20 fps in the window.

Caveat: at ~16 fps a 5 s window holds only ~80 intervals, so the
nearest-rank 99th percentile is its worst interval. It is a
useful alarm, not a stable statistic (see §3).

### 1.3 Frame-generation shown line (every ~5 s, FG on)

```text
frame generation: shown pictures (generated and the title's own, not title fps)
45.8 a second; between them shortest
…, median 16.2, 95th percentile 50.1, longest …; … of …
under 8 ms (…%), … over 25 ms (…%), … pauses of 250 ms or more left out;
… of the title's own shown late, … title pictures let go; … generated let go
```

This is the **shown-pictures** clock: generated pictures plus the
title's own, each timed where its present returned. `pictures shown a
second` is the number people quote as "generated FPS". It says nothing
about title work, input latency, or how evenly the pictures were
spaced — the rest of the line does that (see §5). Intervals of 250 ms
or more (menus, loading) are excluded. XeSS frame generation writes
its own variant (`XeSS frame generation: … presents a second, …
pictures shown; …`); FSR FG through AMD's swap chain is paced by that
swap chain. Do not compare shown-picture spacing across generators as
if one pacer produced all of them.

### 1.4 Card-memory line (every ~10 s, and when use passes budget)

```text
card memory: the card's own 5781 MB in use of a budget of 5072 MB
(2795 MB of it reserved for the process); the PC's shared with the
card 741 MB in use; the layer's account on the card 4972 MB, largest:
texture objects 1110, alias pool, shared 866, title memory copies 711,
geometry pieces 608, bind scratch/tables 461; committed of 64 KiB or
more 1331, rounded to 256 KiB steps about 201 MB more (…); free in
the layer's heaps 448 MB (of it streamed textures' 422)
card memory, streamed textures' heaps: textures 18 heaps 576 MB,
342 free [empty …, to 25% …, to 50% …, fuller …], largest hole …
```

- `the card's own … in use of a budget of …` — the system's count for
  this process. The budget is **not** the card's physical VRAM: a 6 GB
  card showed a budget falling from 5,335 MB to ~5,050–5,070 MB during
  play, and 8 GB cards commonly show ~6,500–7,400 MB. The budget moves
  while other programs use the card. Judge headroom against the budget
  in the same line, never against "6 GB"/"8 GB" on the box.
- `the PC's shared with the card … in use` — system memory the card is
  using. Some shared use is normal even when nothing is paging
  (medians of 550–1,230 MB appeared in logs that never went over
  budget), so **shared MB alone does not prove paging**. Paging is
  proven by sustained use *over* budget together with the warnings
  below and collapsing frame times.
- `the layer's account` and its largest pools — what the layer itself
  can name. The gap between system use and the account is unnamed
  memory (driver/runtime, swap chain, pipelines, descriptor heaps,
  other processes, reserve). Do not sum pools naively and do not expect
  the account to equal the system count.
- `free in the layer's heaps` — reserved-but-unused space inside layer
  heaps. Large free space *while over budget* (448 MB in the example)
  means fragmentation/retention is stranding VRAM that cannot fund
  higher texture mips; it is a layer problem to report, not headroom
  you can spend.
- The streamed-textures heap line shows how full those heaps are;
  many heaps at ≤25% full while over budget is the same stranding
  signature.

Two warnings matter more than the periodic line:

```text
card memory: full, N MB in use of a budget of M MB for S s: the system
moves what is past the budget to the PC's memory and the card's frames
take many times longer. …
card memory: the card stalls near its budget, … with the layer waiting
on it W ms of the last second, for S s: the system pages the card's
memory …
```

`full` fires after use stays more than 128 MB past budget for 5 s; the
stall warning fires when use is within 160 MB of budget (or past it)
and the layer waited on the card at least 250 ms of a second, twice in
a row — paging can start *before* the budget is crossed. The suffix
says what happened to streamed textures: a level taken off for the run,
already at their coarsest with nothing left to take off, or auto-drop
disabled. A level taken off is a quality loss the layer was forced
into; the fix direction is reclaiming layer overhead so the level can
come back, not accepting the cut.

A debug-only account line (`the layer's memory on the host device…`)
adds the budget **target** — budget minus a margin of max(budget/16,
256 MB), which is what the layer actually aims to stay under — plus
per-class totals and kept-texture drops. If you only have an info log,
approximate the target as budget − ~320 MB on a ~5,100 MB budget or
budget − ~450 MB on a ~7,100 MB budget (estimate from the formula).

### 1.5 CPU bookkeeping lines (when the features are on)

```text
descriptor tables bound by offset (LARP_TABLE_DIRECT), per frame:
28000 binds (0 entries' list work done), …; lists published 10300,
again …; …
command lists written down (LARP_LIST_THIN), per frame: 231.0 lists
of 1260 calls; … 1.5 waits for one being recorded, 8.8 ms; …
1.0 submissions' settles, 17.9 ms from entry to return; 1.0 sent,
19.0 ms from entry to their first send, …
```

Binds/publishes are summed CPU work across threads: tens of thousands
per frame is the current normal on RDNA1 (see §8), and the count alone
does not say how much landed on the frame's critical path. The thin
line's settle and entry→first-send figures *are* critical-path shaped:
a submission waiting ~18 ms before its first send, inside a ~48 ms
frame, is a named tail contributor. Absence of the thin line means the
feature is off or unlogged on that build — in one 23-log set only 1 log
had it — so "no settle line" never proves "no settle cost".

## 2. Title FPS vs generated FPS: never pool

Worked example from a real anonymised 6 GB log (RX 5600 XT, 4-core CPU,
1080p output, FSR native, MVFG 3x, texture −2, lod 0.5): the player
reported "15 actual / 44 generated". The log agrees with both numbers
and shows why only one of them is performance:

| Clock | Median | What it means |
|---|---:|---|
| Title frames | 16.1 fps (61.8 ms) | Game simulation, input, real work |
| Shown pictures (MVFG 3x) | ~45.8/s | 2 generated + 1 title picture per title frame |

15 × 3 = 45, so the generated headline is arithmetic, not speed. The
shown spacing in that log was bunched (median interval 16.2 ms against
an ideal ~21.8 ms at that rate, ~21% of intervals under 8 ms, ~35%
over 25 ms), so motion juddered despite the 44–46/s headline. Rules:

- Report title fps and shown pictures/s as separate numbers, always
  with the FG multiplier and generator.
- 1%/0.1% lows (§3) are computed on **title** frame times only. A
  "1% low" computed over generated pictures measures the pacer, not
  the game, and flatters it.
- If FG silently fell back (asked 4x, ran 2x; asked DLSS FG, ran MVFG
  or off — all seen in logs), the shown rate changes meaning. Check the
  `frame generation: on, N generated to each frame (Mx)` line and any
  `… frame generation is off for the rest of the run` error before
  interpreting the shown line.

## 3. Median, p95, p99, and 1%/0.1% lows

Frame times, not FPS, are the distribution. Convert at the end:
fps = 1000 / ms.

- **Median (p50)** — the typical frame. Robust; the right "how fast is
  it" number alongside draws/frame.
- **p95 / p99 / p99.9** — the frame time that 5% / 1% / 0.1% of frames
  exceed. These describe the slow shoulder. In the logs analysed so
  far the lows problem is mostly a *wide, shifted distribution*, not
  rare hitches on a healthy one: e.g. an 8 GB log with p50 ~43.9 ms
  had p95 ~61.8 ms and p99 ~70.0 ms (model estimates, below), so its
  "1% low" is sustained slow frames, and hitch-hunting alone will not
  move it.
- **1% low / 0.1% low** has two definitions in the wild; state which:
  (a) *percentile low* = 1000 / p99 (or p99.9) ms; (b) *worst-k low* =
  1000 / (mean of the slowest 1% or 0.1% of frames). They differ
  materially — same 6 GB log: 1% low ≈8.6 fps by (a), ≈6.6 fps by (b)
  (model estimates). Never compare one definition against the other.

**Sample-count needs.** A percentile is only as real as the number of
frames in its tail:

| Claim | Minimum title frames | Why |
|---|---:|---|
| p95 | ~1,000 | ~50 frames past it |
| p99 / 1% low | ~3,000 | ~30 frames in the tail |
| p99.9 / 0.1% low | ~30,000 | ~30 frames; at 16 fps that is ~31 minutes |

Current logs have no per-frame timestamps, only ~5 s window summaries,
so pooled percentiles from them are **model estimates** reconstructed
from window distribution points, and a 0.1% tail in a typical session
is ~3 frames (often including a ~700–970 ms world-entry hitch). Treat
any 0.1% low quoted from a normal log as unusable, any 1% low as an
estimate with wide bounds, and never average window percentiles
together — pool frames, or say you cannot. Segment first: gameplay
windows only (draws/frame in the thousands), entry/loading frames
excluded or reported separately, warm and cold shader caches never
mixed.

## 4. VRAM: used, budget, paging, shared

Reading order for each card-memory line: (1) used vs budget — over, and
by how much, for how many consecutive lines; (2) shared trend;
(3) account gap and largest pools; (4) free-in-heaps and streamed-heap
fill; (5) any `full`/stall warning and texture-level suffix.

What the anonymised logs show:

- **Paging is a cliff, not a slope.** Field data recorded in the code:
  20–37 MB past budget on an RX 5700 XT ran like under budget
  (16–21 fps); 193 MB past ran at 4–5 fps with 150–190 ms card time.
  Another session waited 32–39 ms/frame on the card for 15 s while
  still 75–123 MB *under* budget, crossed by 10 MB, and the device was
  removed 6 s later. Small excesses matter; "only a bit over" is not
  reassurance, and sustained excess is an emergency, not a tuning
  state.
- **It is not only a 6 GB problem.** In a 23-log set (17 gameplay),
  6/17 logs went over budget at some point and 3/17 sustained it — all
  8 GB cards at native/1440p/Series X settings. The sole 6 GB gameplay
  log (720p output, ~480p internal, texture −1, stream budget
  2,000 MB) never went over (median ~146 MB under) and held a clean
  30 fps cap. Conversely the 6 GB baseline at 1080p native-ish settings
  sat a median ~568 MB over (peak 709 MB over, shared ~741 MB) with
  texture already −2 and nothing left to take off. Internal resolution,
  console mode and fixed layer overheads decide paging more than the
  badge on the card.
- **Collapse signature:** use climbing to 128–174% of budget with fps
  falling by two-thirds or more (e.g. 20.4→6.9, 17.8→4.4) and not
  recovering at lower resolution was seen after upscaler-mode changes
  mid-run. If used/budget jumps by gigabytes between lines while
  settings changed, report the sequence — that pattern is a retention
  bug shape, not "the scene got heavy".
- **Over budget ≠ crash, and under budget ≠ safe.** The worst
  over-budget sessions in the set ended cleanly; crashes also occurred
  under budget. Do not use VRAM alone to explain a crash, or a clean
  exit to excuse sustained paging.

Good looks like: used at or under target (budget − margin) across
gameplay lines, shared roughly flat, no `full`/stall warnings, texture
levels at the player's setting, free-in-heaps modest. Bad looks like:
repeated lines over budget, shared climbing with them, warnings firing,
auto texture drop, or hundreds of MB stranded free in heaps while over.

## 5. MVFG bunching: when generated FPS lies

Ideal spacing is title frame time ÷ multiplier (at 16 title fps and
3x, ~20.8 ms between shown pictures). Bunching is pictures arriving in
clusters — some almost together, then a gap — so the average rate
looks right while motion stutters. Signs in the shown line:

- median interval far **below** ideal spacing (clusters), with p95 far
  above it (the gaps);
- a large `under 8 ms` share — in long MVFG 3x/4x sessions, 26–45% of
  intervals were under 8 ms (21% in the 6 GB baseline), with 23–33%
  over 25 ms;
- non-trivial `title's own shown late` (the next title frame arrived
  before the previous picture was shown; 18.5% of title pictures in
  one stint) and `generated let go` (5.5% there) — the pacer is
  discarding work it already paid for.

Contrast: the cleanest MVFG sample in the set (short, entry-only — do
not generalise) had 7.6% under 8 ms. FSR FG 2x bunches differently:
under-8 ms shares of 1–24%, but 40–77% over 25 ms in most logs, which
at ~20 title fps is partly arithmetic (2x spacing would be 25 ms even
if perfect) rather than purely pacer error. Judge FSR FG against its
own ideal spacing, not MVFG's thresholds.

Bunching is a pacing defect, not a reason to cut quality: retiming the
same pictures fixes perceived lows without touching image quality, and
title lows are unchanged by it. Report both clocks before and after
any pacing change.

## 6. Draws/frame and dropped indirect executions

Draws/frame tracks scene load and predicts average frame time in the
baselines (~+4.7 to +5.8 ms per extra 1,000 draws, correlation
0.79–0.88), but predicts p99 weakly — the tail is usually bookkeeping,
paging or pacing, not raw draw count. Typical gameplay medians:
~5,500 draws/frame on RX 5700 XT logs, ~5,680 on the 6 GB baseline,
~4,011 in the clean 6 GB log at lower internal resolution. A window
with <1,000 draws is not gameplay; exclude it from FPS claims.

Dropped indirect executions are `ExecuteIndirect` calls the layer did
not run. The release counter aggregates every reason: deliberately
skipped/left-out pipelines, structure-builder work, no host pipeline,
kind mismatch, arguments/count outside title buffers, no host
signature, clamp failure, mesh-records not run, prepare/bind failure.
So the count alone cannot prove missing geometry. What the logs show:

- RDNA1/Pascal gameplay medians: **532–974 per frame** (median ~750),
  plus exactly **5** no-host-pipeline drops per frame in 14/17 logs —
  a fixed policy-skip shape.
- The one RDNA2 (RT-capable) log: exactly **32** indirect and **0**
  no-pipeline drops. That contrast is the strongest evidence that most
  RDNA1 drops are left-out RT-related bins being issued and rejected
  every frame — expected behaviour on a card without RT, but wasted
  CPU per rejection, and worth fast-pathing.
- A sudden change in the count at constant draws/frame, or a
  `indirect execution: dropped (said once per signature)` warning with
  a new signature, is reportable. A steady ~600–900 on RDNA1 is, today,
  normal background — do not chase it as "missing objects" without a
  visible artefact, and do not re-enable left-out work naively: at
  least one omission (fog local lights) was removed for ~4.3 ms/frame,
  so restoring it is a quality/perf decision, not a bug fix by default.

## 7. Pipeline queue ("being made")

`(M being made)` is host pipelines queued and not yet made. Reading it:

- **Warm cache:** drains to 0 and stays there (11/17 gameplay logs).
  In-play first-use waits are then tiny (baseline totals ~16 ms across
  a whole session). Queue ≈ 0 with a bad tail means look elsewhere —
  in the 6 GB baseline the worst tail had an empty queue.
- **Cold cache:** 6/17 logs ended with 6,657–33,554 still queued, and
  first-use waits become the tail: longest single waits of 0.44–2.3 s
  and totals up to ~36 s in the worst cold logs. Background compilation
  also competes for CPU during early play (20,201 pipelines in 143 s
  on 2 workers in the 4-core baseline, alongside audio starvation).
- A large queue at menu/loading that drains before gameplay is the
  hold working as intended. A large queue *during* gameplay, or
  `host pipelines: all made` arriving minutes into play, means early
  frame times are compile-contaminated: segment them out of any lows
  claim and say the cache was cold.

## 8. CPU prepare vs critical path

`ms preparing` is summed submission-preparation time per frame, not a
wall-clock slice of the frame, and it excludes title recording, bind
work on other threads, streaming, audio and background compilation.
Baselines: 10.3 ms median inside a 61.8 ms frame (6 GB, 4-core) with
only ~0.1 ms named as copies; 5700 XT logs median 7.4 ms (range
2.1–15.1 ms) inside ~55 ms frames. Binds run 13k–34k/frame and
publishes 4.9k–13k/frame across logs (fastest log still 16.7k binds +
6.4k publishes) — that is the fixed layer tax, summed over threads.

To judge whether CPU is on the critical path, combine: preparing share
of frame time, thin settle/entry→first-send (§1.5), present-interval
judder, and whether frame time tracks draws/frame. High summed CPU
with even intervals is throughput; modest averages with a fat p95/p99
and large settle waits is a critical-path tail. On 4-core/8-thread
machines also check the thread picture (recorders, pipeline workers,
DirectStorage workers, audio): in the 6 GB baseline, audio dry blocks
(median ~1,700/window) coexisted with background compilation — that is
scheduling starvation, and "lowest priority" workers are not free on
4 physical cores. Dry-block counts are ring-empty-at-publish counts,
not proven audible underruns; report them as such.

## 9. What good and bad look like: 5600 XT 6 GB vs 5700 XT 8 GB

Anonymised real ranges; settings are part of the data. Versions in the
23-log set were recoverable for only 8–9 logs (1.0.8–1.0.11) — do not
pool them as one build, and do not compare against a different build
as if only hardware changed. Quality was already cut in 22/22 started
runs in that set (texture −1 modal, draw/crowd/traffic scale cuts,
lod 0.5/0.25 in 11/22), so these FPS figures are *after* trades, not
at full quality.

### RX 5600 XT 6 GB

| Case | Settings | Title fps | Frame distribution | VRAM |
|---|---|---:|---|---|
| Bad (baseline) | 1080p, FSR native, MVFG 3x, texture −2, lod 0.5, 4c/8t | median 16.1 (windows 12.6–23.9) | p50 ~60.6 ms, p95 ~100.2, p99 ~116.8 (estimates); 74% of presents >50 ms; judder median 17.2 ms | median ~568 MB over budget, shared ~736 MB; full warning in first gameplay minute, nothing left to take off |
| Good (6 GB OEM sibling) | 720p→~480p internal, FSR quality, FG off, texture −1, 6c/12t | 30.0 cap held | p99 49.7 ms | never over (median ~146 MB under), queue empty, no crashes in 17 min |

Reading: the same VRAM size is fine when internal resolution and
stream budget are honest, and pages hard when fixed overheads plus
1080p-native settings exceed a ~5,050 MB budget. "6 GB pages" and
"6 GB is fine" are both incomplete without settings.

### RX 5700 XT 8 GB

| Case | Settings | Title fps | Frame distribution | VRAM |
|---|---|---:|---|---|
| Typical (10 gameplay logs) | mixed 720p–1440p internal, texture −1 modal | median ~19.5, range 12.6–33.0 | — | mostly under; sustained over only at native/1440p/Series X |
| Baseline | 1488×832 internal → 1440p out, DLSS balanced, FG off, texture −1, 8c/16t | window median ~21 (47.6 ms) | p50 ~43.9 ms, p95 ~61.8, p99 ~70.0, p99.9 ~94.7 (estimates); 31% >50 ms; judder median 4.1 ms | 6,131/7,050 MB, not VRAM-bound; tail was thin settle (~8.8 ms median waits) |
| Best in set | 1080p out, 720p internal, DLSS quality, FSR FG 2x, texture −1, lod 0.5 | 33.0 | 1% low ≈18.8 fps (1000/p99 proxy) | 6,183 MB, under budget |
| Bad (mode-cycling collapse) | 1440p, upscaler mode changed mid-run, MVFG 4x | 17.8→4.4 | — | own use to 11,433 MB vs ~6,566 MB budget |

Reading: there is no "~20 fps 5700 XT ceiling" — the spread is
internal resolution, console mode, scene draws and fixed CPU tax. A
5700 XT log at ~20 fps with ~5,500 draws, ~7 ms preparing, ~750
dropped indirect and VRAM under budget is *typical*, not broken; the
same fps with sustained over-budget VRAM, a five-figure pipeline
queue, or MVFG under-8 ms share above ~25% has a named problem to
report. Conversely 30+ fps achieved only after texture/LOD/draw cuts
must be quoted with those cuts.

## 10. Reporting a performance problem from a log

Include, or the numbers cannot be interpreted:

1. Card, VRAM, CPU cores/threads, RAM; build version if known.
2. Output resolution, internal/upscaler mode, console mode, FG
   generator + multiplier *as actually running* (check the on/off
   lines), texture detail, lod scale, draw/crowd/traffic scale, frame
   cap. Note any mid-run settings changes and when.
3. Gameplay-only title fps median with draws/frame, present-interval
   median/p95 and over-50 ms share, over how many frames/windows.
   State the 1%-low definition if you quote one; do not quote a 0.1%
   low from a normal session.
4. Shown pictures/s and under-8/over-25 shares if FG was on — separate
   from title fps.
5. Card-memory used/budget/shared trend, any `full`/stall warnings,
   texture-level suffix, largest pools, free-in-heaps.
6. Dropped indirect and no-pipeline counts, pipeline queue at start
   and end of gameplay, whether the shader cache was cold.
7. Scene/route and session timestamps for the bad stretch; screenshot
   or video if the complaint is pop-in or missing effects (counts
   alone cannot prove either).

Do not pool menu with gameplay, title with generated, warm with cold
cache, or different quality settings — and label every reconstructed
percentile as an estimate. That discipline is what makes the next log
comparable to yours.
