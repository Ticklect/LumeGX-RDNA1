# RDNA 1 settings guide: what each setting really costs

For RX 5000-series cards (RX 5500 XT, 5600 XT, 5700, 5700 XT and relatives). These cards have no
mesh shaders, no barycentrics and no ray tracing, so the layer stands in for all three: mesh
programs run as compute programs writing **mesh records**, barycentrics come from a geometry stage
of ours, ray queries miss, and the bounce light ray tracing would have given is replaced by our
screen-probe lighting (see the README's RDNA 1 section). No setting below gives the card those
features back, and no setting should be lowered on the promise that it will.

This guide is honest about direction, not numbers. Where an effect is marked **uncertain**, it has
not been measured on RDNA 1 hardware in a controlled comparison, and anyone quoting you an exact
fps gain for it is guessing. Community logs shared so far (anonymised, aggregated) show the same
pattern again and again: quality already cut in nearly every run — textures a level down, draw
distance around 60%, crowd and traffic around 50%, object detail halved or quartered — and the
frame rate still limited, often by the processor and the layer's per-frame bookkeeping rather than
by the picture settings. Cutting more picture does not reliably buy those frames back. It only
makes the picture worse. Lower a setting when you can name the bottleneck it relieves, change one
thing at a time, and check in the same place.

## The two choices that frame everything

**Console (Series S / Series X / PS5 Pro)** is how the game looks; **Profile (Optimized / Balanced /
High Quality)** is how fast it runs. Neither changes the other
([launcher profiles](launcher-profiles.md)). On RDNA 1, start from **Series S**: it is the lighter
console preset and the one the RDNA 1 start script uses. Series X and PS5 Pro ask for more of
everything — more streamed memory, higher internal targets — and on an 8 GB card that is exactly
the combination community logs show running over its memory budget and paging, even while 6 GB
cards at Series S settings did not. That is a small, uncontrolled sample, not a law, but "8 GB,
Series X, native or 1440p" is the known-risk corner, not "6 GB".

Know what the profiles actually do before picking one. **Optimized trades picture for speed, by
design**: upscaler on Performance, textures one level down, draw distance 60%, pedestrians and
traffic 50%, simple lighting on, sharpening raised to 0.4 to mask the softer picture. **Balanced**
keeps full textures (subject to the card-memory cap below) and the usual lighting, with the
upscaler on Balanced, draw distance 80%,
crowd and traffic 65% and a 40 fps cap. **High Quality** is native-size upscaling, draw distance
125% and a full world; the launcher never recommends it for a card without mesh shaders. If you
pick Optimized, you have already made most of the cuts in this guide — do not then make them again
by hand on top.

## Setting by setting

Directions are for **lowering** the setting (or, where noted, turning it on). "FPS" means the
title's own frame rate, not generated pictures.

### Resolution and upscaling — the sharpness budget

| Setting | Picture cost of lowering | VRAM | CPU | FPS | Notes |
|---|---|---|---|---|---|
| **Resolution** (`resolution`) | Everything is rendered and presented smaller; the whole picture softens | Down | Little change (uncertain) | Up if the card was the limit; little if the processor was | Takes effect at start only. Lowering this *and* the upscaler mode stacks two cuts for one saving — pick one |
| **Upscaler** (`upscaler`: FSR / XeSS / off) | FSR 3.1 is what answers on RDNA 1 (the console's FSR 4 does not run here). Off means the title's own upscaler at two thirds of output size | Uncertain | Uncertain | Uncertain | Changing the upscaler rebuilds the frame: restart the game afterwards (see below) |
| **Upscaler mode** (`upscaler_mode`) | Direct and visible. Render size per side: native 1.0, quality 0.667, balanced 0.58, performance 0.5, ultra performance 0.333. Performance renders a quarter of the pixels of native | Down | Little change (uncertain) | Up when card-bound | This is the single biggest honest lever on the card's work, and the single biggest sharpness cost. Quality or Balanced is the sane RDNA 1 range at 1080p; Performance is a real trade, Ultra Performance a large one |
| **Sharpening** (`upscaler_sharpening`) | Raising it does not restore detail; it adds edge contrast and, pushed, halos and shimmer | No change expected | No change expected | No change expected | Do not raise sharpening to "pay back" a lower upscaler mode. 0.2 is the default; 0.4 in Optimized is masking, not quality |
| **Render scale, title's** (`scaling_mode`) | Softens like the upscaler mode | Down | Uncertain | Up when card-bound | Only matters while no DLSS/FSR upscaler is active; with FSR on, the upscaler mode's size is used instead. Changing both does nothing extra |
| **Temporal anti-aliasing** (`taa`) | Off: more shimmer and crawling edges. On top of an upscaler: double temporal filtering, a softer picture | Uncertain | Uncertain | Uncertain | With FSR active the layer already sets TAA to 0 for you. In shared logs TAA-off was mostly this automatic behaviour, not a choice anyone made — do not chase it as a performance setting, and do not force it back on expecting a sharper picture |

### Textures and streaming memory — the VRAM budget

| Setting | Picture cost of lowering | VRAM | CPU | FPS | Notes |
|---|---|---|---|---|---|
| **Texture detail** (`texture_detail`: full / 1 / 2 levels down) | Streamed textures one or two levels coarser **at every distance**, including right in front of you. Each level down takes about three quarters off the nearest textures' memory | Down, a lot | Uncertain | Only up if the card was paging; otherwise expect little or nothing | This is a memory setting, not a speed setting. Lower it when the VRAM row of the F9 panel shows the card full — not before. The launcher already caps it by card memory when a profile is applied: one level down under 9 GB, two under 7 GB, so on RDNA 1 a profile may have made this cut for you |
| **Streaming memory** (`stream_budget`) | Too low: textures and geometry arrive late or stay coarse — pop-in and blur that comes and goes. It does not make the settled picture sharper or softer by itself | Down (it is a cap on streamed content) | Uncertain | Down if set so low the title starves; up only if it stops paging | Leave it on **auto** unless you have evidence: auto is 2000 MB on a 6 GB card, 3000 MB from 8 GB. On the RX 5700 XT test system 1500 MB starved the title. Lowering the budget to fix stutter you have not traced to paging usually trades one problem for pop-in |

A warning from the logs: texture cuts did **not** reliably buy frame rate or even memory headroom
in the runs shared so far, because much of the memory pressure sits in the layer's own pools and
retained textures, not in the streamed content these two settings govern. If the card still pages
with textures a level down, cutting them again is unlikely to be the answer; check the console
choice and output size first.

### The world — draw distance and population

These three are the processor settings. On RDNA 1 the layer's per-frame work (binds, records,
bookkeeping) is heavy, and on a small processor it, not the card, sets the frame rate. Fewer
objects and people means fewer draws for both.

| Setting | Picture cost of lowering | VRAM | CPU | FPS | Notes |
|---|---|---|---|---|---|
| **Draw distance** (`draw_scale`, 20%–150%) | Objects and grass keep their detail for a shorter distance; below 100% small objects are culled sooner. Pop-in moves closer | Slightly down (uncertain) | Down | Up when processor-bound | Live, no restart. 60% (Optimized) is a visible cut; 80% (Balanced) a milder one |
| **Object detail distance** (`lod_scale`; launcher **World detail**, `world_lod`) | The same distances `draw_scale` scales, set directly: 0.5 halves them, 0.25 quarters them | Slightly down (uncertain) | Down | Up when processor-bound | **An explicit `lod_scale` wins over `draw_scale`** for object distance. Setting both is not two savings; it is one cut plus confusion about which value is in force. Pick one control. Halving it was measured on the RX 5700 XT test system as a real gain in a heavy street — and it is a real, visible loss of world detail, which is why profiles leave it at default |
| **Grass detail distance** (`grass_lod`), **small object cull** (`small_cull_threshold`) | Grass thins sooner; small objects vanish sooner | Uncertain | Down (uncertain) | Uncertain | The fine print under `draw_scale`; an explicit value here also wins over the scale. Leave alone unless you are deliberately tuning |
| **Crowd density** (`crowd_density`, 0%–150%) | Fewer pedestrians, ambient and scenario. The city empties; nothing gets blurrier | Slightly down (uncertain) | Down — fewer people to simulate, skin and draw | Up in busy areas when processor-bound | Live. 50% is half the people. If your frame rate is the same in an empty street, this was never your bottleneck |
| **Traffic density** (`traffic_density`, 0%–150%) | Fewer road and parked vehicles | Slightly down (uncertain) | Down | Up in traffic when processor-bound | Live, as crowd. Halving both is the Optimized profile's world, not a free tweak |

### Lighting — the RDNA 1 stand-in

| Setting | Picture cost | VRAM | CPU | FPS | Notes |
|---|---|---|---|---|---|
| **Simple lighting** (`simple_light`, on/off) | On: a softer, simpler diffuse light from a coarse grid of last frame's colour, in place of the screen-probe trace and lighting set. Rooms and shade lose definition | Uncertain | Uncertain | Up expected (less lighting work on the card); size uncertain | Only does anything on cards without ray tracing — which is every RDNA 1 card. This is a lighting-quality trade, not a free optimisation: if interiors look flat with it on, that is the setting, not a bug. Optimized turns it on; Balanced and High Quality leave it off |
| Ray-traced shadow / GI keys (`rt_local_shadows`, `rt_directional_shadows`, `rt_lod_light_shadows`, `bvh_quality`, `global_illumination_quality`) | On RDNA 1 ray queries miss and structure walks answer empty: these passes run and find nothing, and our lighting stands in | Uncertain | Uncertain | **Uncertain — do not lower these expecting frames** | They are held at fixed values for the PS5 Pro console choice on cards without ray queries. Outside that, changing them is untested territory; any effect is unmeasured |
| Title quality keys (sun/local shadow quality, lighting, reflection, volumetrics, water, particles, tessellation, and the rest of the F10 "untested" page) | Each lowers what it names, if the title reads it at all | Uncertain | Uncertain | Uncertain | These are the title's own fields, exposed as found; several have no reader anyone has located (`texture_quality` among them — changing it is known to do nothing). Treat the whole page as experiments: one at a time, screenshot before and after, and do not stack them into a "low preset" on faith |

### Frame rate, frame generation and pacing

| Setting | What it does | Cost |
|---|---|---|
| **Frame-rate cap** (`frame_rate`: 30 / 40 / 60) | The rate the title aims for. A cap below what the machine can do gives steadier frame times and a quieter card; it does not make slow frames faster | A 30 cap on a machine that dips to 25 still dips. The launcher caps cards without mesh shaders at 30 in its recommendation, and Balanced uses 40 — a steady 40 usually feels better than an unsteady 60 target |
| **Frame generation** (`frame_generation`, `frame_generator`: FSR or MVFG on RDNA 1) | Generates pictures between the title's frames: FSR makes one (2x), MVFG up to three (4x). The displayed rate rises; **the title's frame rate, simulation and input response do not** | Generated pictures are interpolated, with artefacts around fast motion and interface elements, and generation itself costs card and processor time and memory. At a low title rate the generated pictures bunch unevenly in shared logs — a high displayed number with judder underneath. Judge it by smoothness, never by the counter. If it silently does nothing, check the log: a generator that fails can fall back or stay off without telling you in the menu |
| **Sync interval** (`sync_interval`: 1–4) | Display refreshes per frame; sets the rate only while the frame-rate cap is 0. There is no 0 — the title has no such value | Not a performance setting. Leave it unless you know why |
| **Anti-Lag 2** (`antilag2`) | The driver starts each frame's tick as late as the card can take it, so input shows sooner | No picture cost. Off by itself while frame generation runs. Latency, not frame rate |

### Taste settings — not performance settings

Exposure, gamma, motion blur and its limit and scale, vignette, film grain and lens flares change
how the picture looks, not how much work it is, in any way measured here. Turn film grain or
vignette off because you dislike them, not for frames. (Film grain and lens flares are not yet
confirmed to do anything in game at all.)

## 6 GB and 8 GB, specifically

- **6 GB (5600 XT and relatives):** Series S, streaming memory on auto (2000 MB), upscaler Quality
  or Balanced at 1080p. A profile will put textures two levels down; that is the launcher's memory
  rule, and it is the first thing to try raising back to one level if the F9 VRAM row shows room —
  texture detail is the most visible cut on this list. The one 6 GB system in the shared logs
  never paged and was among the fastest, which says the card size alone is not destiny; console
  choice and output size matter as much.
- **8 GB (5700 / 5700 XT):** Series S, auto streaming memory (3000 MB), FSR Quality or Balanced.
  A profile puts textures one level down; try full if VRAM allows. The known bad corner is Series
  X or PS5 Pro at 1440p or native: that is where sustained over-budget paging showed up. If you
  want the Series X look, watch the F9 VRAM row while driving across the map, not standing still.
- **Both:** if the frame rate is processor-bound — same rate at native and at Performance
  upscaling is the tell — no picture setting fixes it. Draw distance and crowd/traffic are the
  only settings above that take work off the processor, and they cost world, not sharpness.

## What not to lower

1. **Texture detail before checking VRAM.** It blurs everything, near and far, and if the card was
   not paging it buys nothing measurable.
2. **`lod_scale` and `draw_scale` together.** One wins, the other misleads, and 0.25 object detail
   on top of 60% draw distance is a much emptier world than either number suggests alone.
3. **Crowd and traffic to fix a card-bound frame rate.** Empty streets do not make the card faster.
4. **The upscaler mode and the resolution together.** Two sharpness cuts, one saving.
5. **Sharpening up, to compensate.** It masks; it does not restore, and it shimmers.
6. **Ray-traced quality keys on RDNA 1.** The rays already miss. Unmeasured at best.
7. **Streaming memory below auto on a hunch.** Starving the streamer causes the pop-in people then
   blame on other settings.
8. **Frame generation as a substitute for frame rate.** It multiplies displayed pictures, not
   simulation, responsiveness or smoothness at a low base rate.
9. **Anything, several at once.** You will not know which change helped, which hurt, and which did
   nothing — and the settings file will keep all of them.

## Changing settings without fooling yourself

- **Restart after changing the upscaler, its mode, TAA, shadows or sync interval.** A change that
  rebuilds the frame is a known cause of a large frame-rate drop until the game restarts, and
  changing upscaler mode mid-session has been seen to leave card memory held or duplicated. Make
  the change, restart, then judge.
- **Unknown keys in the settings file are silently ignored**, and the file's final state is not
  always the state you played in. If a hand-edited value seems to do nothing, check the log for a
  refused value before concluding the setting is broken.
- **One change, same place, same route.** Frame rate varies more by street than by most settings.
  Note the title's frame rate and the F9 VRAM row, not just the displayed counter with frame
  generation on.
- **Screenshot before and after.** If you cannot see the difference and cannot measure the gain,
  put it back: an unmeasured cut is just a worse picture you keep forever.

## Credits

Draw distance, crowd and traffic scaling are ported from larpcity (GPL-3.0); the profile steps for
draw distance and density and the texture memory limits follow AURIX RX (GPL-3.0). See
[launcher profiles](launcher-profiles.md) for the full attribution.
