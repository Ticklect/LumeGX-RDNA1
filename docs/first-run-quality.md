# First run: quality settings, explained

For the first time you open the launcher's Quality page — and for anyone on an RX 5000
(RDNA1) card wondering whether a slow game means a wrong setting. Short version: start
from **Recommended settings**, play a few minutes, then change **one thing at a time**.
Nothing on this page can damage anything; every choice can be changed back.

## The two choices

- **Console** (Series S / Series X / PS5 Pro) is *how the game looks*: the graphics
  preset the game itself ships for that console.
- **Profile** (Fast · picture cuts — was Optimized / Balanced · smaller world /
  High Quality · heaviest) is *how fast it runs*: upscaler mode, texture level,
  draw distance, crowd and traffic density, frame-rate cap. The names state the
  picture cost; none of them is a free speed-up.

Neither changes the other. **Custom** just means your current values match no profile
exactly — it is not an error.

## Honest expectations on RDNA1 (RX 5000)

- These cards have **no ray tracing and no mesh shaders**. Ray-traced shadows stay
  off, **Series S is the safer console**, and PS5 Pro is not for this card. No setting
  switches those features on; the launcher says so instead of pretending.
- A frame-rate cap (30/40/60) is a **ceiling, not a promise**. In anonymised session
  logs from many RDNA1 systems, gameplay commonly sat around **20 FPS (roughly
  13–33 depending on settings and scene)** even after quality was already cut. If your
  light profile sits near 20–30 FPS, that is the card's limit today, not a mistake
  you made.
- **8 GB cards** can run out of video memory at 1440p / Series X settings and stutter
  from paging; **6 GB** is tighter still. Lower console or textures before blaming
  anything else. More system RAM and closing browsers/overlays helps the lows.
- Frame generation (below) can make motion *look* smoother; it does not make the
  game itself run faster or respond sooner.

## What each cut costs the picture

Change things in roughly this order — biggest speed first, clearest cost stated:

| Setting | Lighter value | What you gain | What it costs visually |
|---|---|---|---|
| Upscaler mode | Native 100% → Quality 67% → Balanced 58% → Performance 50% (render size per side) | The largest single speed lever | A softer, less detailed picture, most visible on fences, foliage, distant signs and text. Sharpening can mask some of it, never restore it |
| Upscaler off (game TAA) | — | No upscaler artefacts | The title handles scaling and anti-aliasing itself (normally about 67% per side), not necessarily native rendering. Compare the same scene |
| Draw distance | 80%, then 60% | Fewer objects drawn per frame | Grass and object detail appear closer to you; pop-in is more noticeable. An explicit object LOD overrides this control for object distance; other scaled distances can still change |
| Pedestrians / Traffic | 65%, then 50% | Less to simulate and draw in busy areas | Emptier streets. No effect on sharpness |
| World detail (LOD) 0.5 | instead of draw distance, not as well as | Fewer distant draws | Distant detail is coarser. An explicit object LOD wins over draw scale for that field; they do not multiply |
| Texture detail | 1 level down (2 on small cards) | Mainly video-memory headroom; sometimes smoother lows | Surfaces look softer up close — road markings, signs, clothing. It does **not** reliably buy FPS; it buys memory |
| Simple lighting | On (no-ray-tracing cards only) | Cheaper lighting | Flatter, softer light; less depth in shade. Ignored where ray tracing is used |
| Streaming budget | Auto (leave it) | — | Too low can make loading stall or textures arrive late. Only lower it if told to for your card size |
| Frame-rate cap | 30 on RDNA1 | Even pacing, less heat | A lower ceiling. An even 30 usually feels better than swinging 22–40 |
| Sharpening | 0.2–0.4 | Crispens an upscaled picture | Too much adds halos and shimmer on edges. It adds no real detail |
| Frame generation | MVFG/FSR 2× first | Smoother-looking motion | Extra latency and possible artefacts around fast movement; the underlying frame rate and responsiveness do not improve. Higher multipliers at a low base rate can feel uneven — 2× is the sane start |
| Console Series S | instead of Series X | Much less memory and GPU load | Lower base detail and resolution targets across the board. On RDNA1 this is usually the right trade |

## A sensible RDNA1 starting point

Recommended settings already does this from your specs (it is a guess from the
hardware, not a benchmark). By hand it is roughly: **Series S, Fast · picture cuts profile,
30 FPS cap, textures a level down on 8 GB or less, frame generation 2× if you like
how it feels**. Then raise one thing at a time — upscaler mode first if the picture
is too soft — and keep the change only if the frame rate survives a busy street,
not just the menu.

## Two warnings worth knowing

- **Restart the game after changing the upscaler mode.** Changing it mid-session has
  been seen to leave video memory held or duplicated, which can collapse performance
  until the next launch.
- If a setting seems to do nothing, check you are not stacking two cuts that overlap
  (LOD + draw distance) or expecting a memory setting (textures, streaming budget)
  to buy frame rate. One change, one busy street, then decide.

## Credits

Original explanatory copy for LumeGX-RDNA1, GPL-3.0-or-later like the rest of this
repository. Profile values and their upstream credits (AURIX RX, PengVIn, Hufflez;
all GPL-3.0) are listed in [launcher-profiles.md](launcher-profiles.md). Expectations
above summarise anonymised, aggregated session logs; no individual's data is shown.
