# LOCAL DRAFT — NOT A RELEASE

> **This is a local draft of possible release notes. It is not a release, not a
> changelog entry, and not an announcement.**
>
> These draft notes cover part of the private review candidate (on v1.0.11,
> base `639af72`) that is **pending Leon's review, a Windows build, and
> before/after testing on RDNA1 hardware** (RX 5000 series, e.g. RX 5600 XT /
> RX 5700 XT). Nothing here has been merged, published, or sent upstream.
>
> **No frame-rate improvement has been measured yet.** Nothing in this draft
> has run on RDNA1 hardware as a combined build. Where a number appears, it is
> either a size that can be counted in the code, a figure from an earlier log,
> or a simulation — and it is labelled as such. Expected effects are described
> as what the change is *meant* to do, not as results.
>
> Do not copy this into `CHANGELOG.md`, a version file, or a release post
> until the checks at the end of this draft have been done and the wording has
> been updated with whatever those checks actually showed. The appendix
> mapping sections to internal patch numbers is for review only and should be
> removed before any publication.

---

## Draft notes — unreleased, version not assigned

A set of performance, memory, and correctness changes aimed mainly at RDNA1
cards (RX 5000 series) and smaller processors, where the logs showed the game
spending time and graphics memory on bookkeeping rather than on the picture.
The aim throughout: the same picture, with less wasted work — no setting,
resolution, texture level, or effect is quietly turned down to buy speed.
The few places where a default could change what you see, and when, are
called out explicitly under "Choices that still need a decision" below.

### Performance and stutter

- **Frame generation paces its pictures evenly instead of bunching them.**
  Generated pictures were scheduled from a moment before they existed, so
  several could arrive already overdue and be shown back to back, followed by
  a gap. The schedule now starts when the first picture actually reaches the
  screen, and a generated picture that is badly overdue is let go rather than
  shown in a bunch. This targets uneven motion (the share of very short and
  very long gaps between shown pictures), not average frame rate. The trade,
  under overload only, is in "Choices that still need a decision".
- **Background shader/pipeline compiling is governed instead of constant.**
  Compiling work that nobody is waiting for no longer runs at a fixed rate
  for the whole session, competing with the game on every frame. It is
  budgeted by processor size and by whether you are in a menu, loading, or
  playing; work a draw is actually waiting for is never held back. The queue
  is also ordered by what is likely to be needed next, a pipeline is promoted
  when it is first bound rather than first drawn, and stale or long-unused
  warming work is cancelled instead of compiled at full price. On a small
  processor this should mean less compile contention during play; on a large
  one, the backlog should drain faster. Neither has been measured yet.
- **Waiting for a first-use pipeline is bounded — where that is safe.** The
  launcher's Automatic pipeline wait retains its previous no-skipping behaviour.
  Explicit numeric budgets or the adaptive environment opt-in can omit an
  eligible first-use draw; compare cold sequences before choosing one.
- **Less repeated bookkeeping per frame.** Several per-frame jobs that scaled
  badly are now proportional to what actually changed: with experimental table narrowing enabled, descriptor tables can avoid
  being republished wholesale because an unrelated slot ended (in the
  logs, roughly ten thousand table publishes a frame, although only a few
  dozen entries had actually moved); draining held submissions no longer
  rescans and reshuffles the whole queue; overlapping memory-watch requests
  are asked once instead of once each; and preparing a submission sent ahead
  of the graphics card does its planning once instead of up to three times.
  These target the worst frames (the tail), not the average, and no median
  improvement is claimed.
- **Small processors get a thread budget that fits them.** On an
  8-thread PC the defaults no longer start more recording threads than the
  machine can feed while leaving audio to starve. Recorders, async compute,
  background compiling, storage, and audio priority are now chosen together
  from one table based on processor size; explicit settings still win, and
  machines above 12 threads keep their previous counts. Long recording lists
  also start earlier and finish longest-first, so one long list closed just
  before submission no longer holds the frame up behind short ones.
- **Audio gets its share reserved, and the decoder serves the emptiest ring
  first.** Audio was running below the priority of the work it feeds, and the
  setting meant to raise it silently did nothing on a small processor. The
  decoder now runs at the priority its deadline needs, voices closest to
  running dry are served first, long decode passes are budgeted so they do
  not cluster, and per-frame allocations in the audio path are reused
  instead of remade. The sound itself is unchanged — same mixing, same
  effects, same samples; this is scheduling only. It is meant to reduce dry
  blocks and crackle, and to stop audio competing blindly with recording
  threads. Not yet measured on hardware.
- **Screen-probe (ambient/reflection) passes skip work whose result was
  thrown away.** A few loads and tests in the lighting passes computed
  values that provably never reached the picture, or ran before a cheap test
  that would have skipped them. Those are removed or reordered; nothing
  about probe resolution, count, filter, or history changes, and the output
  is intended to be pixel-identical. The saving is memory bandwidth
  (roughly 33 MB a frame of dead reads at 1080p by count, unmeasured); the
  graphics driver may already have been skipping some of it, in which case
  that part is a no-op rather than a gain.
- **The release build is optimised as a whole program.** Fat link-time
  optimisation with a single code-generation unit lets the compiler inline
  and prune across the whole layer instead of crate by crate. No processor
  features are required beyond the current baseline (no AVX2/x86-64-v3
  floor), crash reporting and its symbol file are kept, and no source,
  shader, or setting changes. Any gain is expected to be a low single-digit
  percentage of processor time at most, and is unmeasured; the cost is a
  slower clean build for developers. The first Windows release build is
  still owed.

### Graphics memory (VRAM)

- **Texture memory is pooled by size class.** Streamed textures were cut
  from one pool of 32 MiB heaps (small cards), so one small surviving
  texture pinned a whole 32 MiB heap, and the free space sat in holes the
  wrong size for the next texture. There are now pools sized for small,
  medium, and large textures (plus render targets and tiny placed textures,
  as before), summing to the same total as before. In a simulation of a
  scene change the pinned, mostly-empty heap space roughly halved; on a
  6 GB card that plausibly returns on the order of 100–150 MB at scene
  changes. That device estimate is unverified and should not be quoted as a saving.
  The simulation measured allocator behaviour, not resident device memory.
- **Textures use holes in existing heaps before asking for a new heap.**
  When the card was over its memory budget — most of the session on a 6 GB
  card in the logs — the allocator could give a texture its own new heap
  without first checking free space in heaps already made. It now asks for
  a hole first, and only makes a heap when nothing fits. How often this
  happened was not counted before; it is counted now, so the size of this
  saving is genuinely unknown until a log says so. Each avoided heap also
  avoids a heap creation on the game's thread.
- **Fixed memory overheads scale with the card's budget.** Three standing
  sizes were reviewed. On 6/8 GB-class budgets the published-table arena and
  list scratch spare halve
  (64 → 32 MiB and 128 → 64 MiB caps), returning roughly 32–96 MiB of
  nominal cap difference, not an observed return of resident memory; mesh records
  retain the upstream 128 MiB default at every budget, because a smaller size was measured to cost
  real frame time. Undersizing any of these costs processor time, never
  picture quality, and each has an override setting.
- **Textures that fail to allocate, or arrive late, now recover.** A texture
  refused under memory pressure used to stay missing for the rest of its
  life, and a texture whose pages arrived late stayed blank. Both are now
  retried a bounded number of times with growing delays, staggered so a
  burst refused together does not come back together, and held back while
  the card is still over its target so recovery does not become its own
  hitch. A texture level change that re-uses levels already on the card no
  longer recopies them, and an incomplete level change keeps showing the
  previous whole texture instead of one with blank pieces. This targets
  permanently missing or black textures and pop-in after pressure spikes;
  nothing is downscaled or approximated to do it.

### Processor (CPU)

Covered above under performance and stutter; in short: optional table
narrowing, cheaper submission planning and queue draining, a thread
budget that fits small processors, audio scheduling that reserves its
share, governed background compiling, and a whole-program-optimised build.
No average processor saving is claimed for the combination, because none
has been measured.

### Quality honesty — defaults and disclosure

- **A fresh install retains v1.0.11's picture settings.** With no launcher.ini,
  textures remain one level down and draw/crowd/traffic remain at the title's
  own choices. A detected card profile is offered separately, not silently
  applied. Stored launcher choices are preserved.
- **Unknown graphics memory.** For an explicitly chosen recommendation only,
  unknown, non-finite or non-positive VRAM uses the conservative one-level tier.
- **Upscaler files are checked before they are offered.** A zero-byte,
  corrupt, truncated, or wrong-architecture DLL previously counted as
  present, so the picker offered upscalers that could not run. Files now
  have to be whole, valid 64-bit DLLs to count; community builds still
  count, and nothing is loaded into the launcher just to test it.
- **Every run's log states what actually ran.** The first log line names the
  console profile, the chosen upscaler and mode, what ran in its place if
  the chosen one was not present whole, sharpening, texture detail, world
  detail, draw/crowd/traffic density, simple lighting, and frame rate — so a
  log can no longer describe a different game from the one on screen.
- **Changing a shader switch can no longer serve the old setting's cached
  translation.** Three switches were missing from the shader cache key, so
  toggling them silently reused translations made for the other setting —
  which also poisoned before/after comparisons. The key is complete now,
  with a test that fails if a future switch is left out. The first run of a
  build with this change retranslates kept shaders once, then caches them
  under the corrected key.

### Fixes

- **A frame-generation failure no longer crashes instead of falling back.**
  The once-only failure log was sized for two generators; the RDNA1
  generator is the third, so its first failure panicked instead of logging
  once and presenting the frame as-is.
- **Draws no longer read the previous draw's constants.** An unset root
  constant buffer (and a few of the layer's own slots) left the previous
  draw's binding in place, so a shader could read or write through stale
  data. Unset now binds zeros, as documented, or the draw is dropped with a
  warning where zeros would be wrong. A draw that accidentally "worked" by
  reading stale constants may look different — more correct, possibly
  different — and the warning lines to watch for are in the test checklist.
- **A failed allocation can no longer corrupt the indirect-draw budget.**
  When a small allocation buffer could not be made — most likely exactly
  when graphics memory is exhausted — a fallback aliased it onto the budget
  buffer and wrote over the execution bound. That batch is now dropped and
  counted instead; ordinary indirect clamping keeps working.
- **Geometry that cannot be read uploads as missing, not as garbage.** An
  unreadable piece previously uploaded uninitialised memory; it now
  zero-fills, so the failure is a missing piece rather than exploded
  geometry. Depth-plane slots are no longer handed out again while still
  leased, and texture re-uploads triggered by the layer's own writes now
  read the new bytes rather than racing ahead of them.
- **Shader translation cannot loop forever on a pathological program.**
  Several translator searches that could spin indefinitely now keep the
  console's safe form, or refuse to a fallback form, with a log line —
  never a cheaper image. Iteration caps rather than time limits, so
  translation does not depend on how busy the machine is. Mode switches
  inside the translator are also restored correctly if something panics
  part-way through.
- **Thread bookkeeping no longer leaks or mislabels.** Finished threads are
  pruned, a reused thread id is not mistaken for its previous owner, a
  thread that changes role is re-tagged instead of keeping its old priority
  room, and a raw processor-affinity mask from the title no longer pins a
  thread to a single host processor on ordinary CPUs. Audio threads are
  labelled as what they are in the usage report, and its counters are no
  longer split across two lines.
- **More of the log says what happened.** Pacing, table publishes, heap
  fill by size class, dedicated heaps, texture retries and recoveries,
  pipeline queue depth and drain rate, present-time forced work, and audio
  deferrals are counted in the release log, so the next before/after
  comparison can be argued from numbers instead of impressions. An opt-in
  asynchronous log writer (`LARP_LOG_ASYNC=1`, off by default) exists to
  test whether the periodic report burst itself costs frame time; it is off
  by default because a crash can lose queued lines.

### Choices that still need a decision

These are not settled by this draft. Each changes a default in a way that
could be visible, so each needs an explicit decision and a hardware check
before it ships as a default. The review restores the prior picture-quality defaults and keeps uncertain
optimisations opt-in; remaining behaviour changes require validation.

1. **Bounded pipeline wait (opt-in).** Numerical budgets and the adaptive
   environment option can skip first-use draws while the shader compiles.
   Automatic and legacy Off keep waiting without a draw-skip budget.
2. **Fresh-install profile.** No hardware recommendation is applied by default.
   A different 6 GB texture floor or changed density requires explicit selection.
3. **Frame-generation catch-up.** Overdue intermediate pictures can be
   skipped. Genuine title pictures are not dropped for spacing by default;
   an explicit experiment can opt into that temporal quality trade.
4. **Descriptor-table narrowing, opt-in.** The default republishes a table
   when its moved epoch changes. `LARP_TABLE_MOVED_NARROW=1` instead
   revalidates recorded dependencies. `LARP_TABLE_VERIFY_MOVED=1` checks
   stable non-exception words, not every final bound word. Keep narrowing
   off outside validation until a Windows RDNA1 soak confirms image parity.

### Known caveats

- **No measured frame-rate, frame-time, or lows improvement exists for this
  combination.** Individual mechanisms are argued from logs, code, counts,
  and one simulation, as labelled above. Anyone quoting a percentage from
  this draft is quoting something it does not say.
- **The combined build has not been built on Windows yet.** The combined
  patch applies cleanly to v1.0.11, and parts were checked individually
  (extracted logic tests, one Windows-target check, one full shader-crate
  test pass), but most Windows-target code — including the merged texture
  heap code — is un-type-checked, and a combined check on the development
  machine timed out without errors, which is not a pass; the submit/queue
  change in particular has no recorded build result of its own. First gate:
  Windows `cargo check` / `cargo test`, then the RDNA1 before/after
  checklist.
- **First run retranslates shaders once** (cache-key completion, above), so
  first-run compile time is not comparable with later runs.
- **Existing settings are untouched** by the fresh-install change; players
  with an existing settings file keep exactly what they had, including
  settings that are too heavy for their card. The recommendation strip
  still offers the lighter profile.
- This is a partial release-note draft, not the inventory of the combined
  diff. Use the exact reviewed diff for its file and feature scope.

### Credits and licences

The current source-identity and attribution check is
[documented separately](review/639af72-external-provenance.md). Source pins
confirm licence text, not byte-by-byte authorship of every imported change.
Unresolved attribution is a publication blocker; inherited launcher credits
are not evidence that new material has been licensed.

---

## Appendix — review map (remove before publication)

Internal patch numbers for Leon's review only. "prN" is the local audit
plan number, not an upstream pull request; none of these has been opened,
pushed, or commented on upstream.

| Section above | Local patches |
|---|---|
| Frame-generation pacing | pr2 |
| Pipeline governor + bounded wait | pr8 (decision 1) |
| Descriptor tables / heap pass | pr5 (decision 4) |
| Held queue / watch asks / submit planning / async log | pr15 |
| Thread budget / thin settle | pr3 |
| Audio budget / XMA pump | pr7 |
| Screen-probe dead work | pr20 |
| Fat LTO build profile | pr26 |
| Size-classed texture heaps | pr18 |
| Hole-first allocation + fixed overheads | pr12 |
| Texture retry / missing pages / level-set reuse | pr14 |
| Fresh install / VRAM detection / DLL checks / disclosure | pr10 (decision 2) |
| Shader cache key + translator hang guards | pr9 |
| Correctness smalls (stale bindings, clamp fallback, zero-fill, depth-plane leases, write order) | pr13 |
| Frame-generation failure crash | pr2 |

Base: v1.0.11, `639af72`. The review map above is not exhaustive; old subset counts
do not describe the complete private candidate.

Before any of this becomes a release note:

1. Leon reviews the combined patch and this draft; decisions 1–4 above are
   made explicitly.
2. Windows build and test pass (`cargo check`, `cargo test`, release link
   with fat LTO).
3. RDNA1 before/after runs per the A/B checklist (6 GB and 8 GB cards,
   small and large processors), including the pr5 verification soak.
4. This draft is rewritten with measured results — or with the relevant
   claims removed where measurement did not support them — and only then
   copied into `CHANGELOG.md` under a real version number.
