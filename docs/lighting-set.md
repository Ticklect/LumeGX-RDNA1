# Lighting without ray tracing

On a card without ray tracing (RX 5000 series and older), or with the title's ray tracing turned off
(`LARP_RAY_QUERIES=0`), the title's screen probes get no light from their rays, and rooms, windows and covered streets
fall dark or flat. The lighting set puts a pass of our own in their place. It lights the probes from what the title
already has:
- the scene on screen;
- its lamps;
- its sky cube;
- the openings of the room.

Light is worked out again each frame; only geometry is kept between frames.

The set is on by default and acts only without ray queries. With ray tracing on, the title's own ray-traced light is
used and the set does nothing.

## Switches

| Switch | Default | What it does |
|---|---|---|
| `LARP_LIGHT_SET` | on | `0` turns the whole set off. |
| `LARP_RAY_QUERIES=0` | (card) | The title's rays all miss and the set traces in their place. Needs a restart to switch. |
| `LARP_SCREEN_PROBES=title` | | Keeps the title's own probe filters; the set's pass is not run. |
| `LARP_PROBE_OPENING_PLANE=0` | on | An opening covered at its own plane (a curtain, a blind, a shut door: most of 3 x 3 points over its face solid in the occupancy grid) gives no light. `LARP_PROBE_OPENING_LOG=1` logs each opening's points. |
| `LARP_PROBE_WORLD_CACHE=1` | off | The title's world light cache is fed from our probes (below). `LARP_PROBE_WORLD_CACHE_LOG=1` logs what was marked and written once a second. |
| `LARP_LIGHT_SCORE=1` | off | Once a second the room's light as numbers in the log, ray tracing on or off (below). |

The set is made of these parts:
- the probe pass's hygiene: cut reset, kept means expiring, sun clamp, non-finite scrub, true
  exposure scale, reprojection, ray jitter, time-based easing;
- the loop break inside;
- the sky cube and the sky term;
- the lamps' level;
- the openings and their solid-angle fill; openings covered at their own plane left out;
- the reflections' fill and the reflections through openings;
- the probe filter;
- the fill for rejected hits;
- the robustness rules: main view, cuts, gaps;
- the ceiling and the firefly clamp inside;
- the local hold on bright hits;
- the quick occupancy carve;
- the window exit rules.

## What it needs from the title

The pass starts at, and writes into, these title dispatches. All of them still run with the title's ray tracing off:
- `CS_ScreenProbes_ActivateProbes`: depth, camera and probe placement. The pass starts here.
- `CS_ScreenProbes_Inject` and `CS_ScreenProbes_RadianceSpatialFilter`: our light is written in their place.
- The first program that binds the title's lamps, and the tiled light list: the lamps' level.
- `CS_FinalGather` and `CS_ScreenProbes_TemporalResolve`: the G-buffer colour and last frame's light.
- `CS_RayMiss`: the title's sky cube. Without it interiors fall dark; the log warns when the set sees no cube.
- `VS_BlitInteriorStencilQuads`: the room's openings.

## The world light cache (`LARP_PROBE_WORLD_CACHE=1`, off)

Besides the screen probes the title keeps a world light cache: 5 levels of 32 x 32 x 32 cells about the camera, each
cell with a probe of L2 SH. Its own trace of the screen probes marks the cells it wants; without ray queries that trace
is left out, so the cache holds only a few probes about the title's sample points, all lit by the sky. Emitters that read
the cache at their own place (the phone's screen, among others) then find nothing indoors and fall to their floor.

With the switch:
- before `CS_LightMixer_ActivateIrradianceCache`, each of our probes marks the cell corner about it that faces the
  camera, as the title's trace did; the title gives those cells probes the same frame;
- after our trace, every cell with a probe gets our light: the SH of the nearest probe of ours on screen inside a room
  (its hemisphere, the other half its mean). Outside the title's values stay, so the street is as before.
- one store: what a cell is given is kept in a store of ours, a slot a cell at the cell's place in the world, tagged
  with that place, whatever probe the title gives the cell. Off screen, behind the camera or hidden, a cell takes what
  is kept for it; seen again, its new light goes into what is kept by a tenth a frame (at 30 frames a second: about the
  title's own resolve's 16 frames, so a frame's jittered rays do not swing it, and a light turned on shows within a
  second). A cell never seen takes inside the mean L0 of its kept neighbours, else the room's mean light.
- the probes' rays inside that reach nothing on screen read the same store: the last cell holding light along the ray
  before the occupancy grid's first solid cell (up to 8 cells of the finest level), times the room's mean colour, in
  place of the room's level. Where the store holds nothing that way, the room's level as before. The sky term, the
  openings and the opening plane are as they were.

The loop probe -> store -> probe cannot brighten the room: the store answers only rays that reached nothing on screen,
and passes on the room's mean colour (at most 0.8) of what it holds, so each turn of the loop keeps less than it got and
the light settles below what the hits and openings give over 1 minus that colour (a card test runs the loop).

The cache's SH is the scene's radiance / 8; our probes' light is x 1/k, so a cell takes ours x k / 8. The cache's
buffers are taken to be a pair that changes places each frame: the fill writes the pair
`CS_LightMixer_SampleIrradianceCache` read this frame, which the emitters then read the next (the log says whether they
do). The title's sampled records of this frame are not changed. Next frame,
`LightMixOutputCS_Scene_Lights` reads the filled cells too, for the lights that read the cache at their own place.

## The light score (`LARP_LIGHT_SCORE=1`, off)

A diagnostic that works with ray tracing on as well as off, so the set's picture and the title's traced one are read
the same way. Once a second the log's `light score` line gives:
- `lit_room`, `lit_all`: the luminance medians of the lit scene (the tiled light's first target, linear as stored,
  the scene's light x 1/k), left third and whole frame, at 64 x 36 points;
- `gather_room`, `gather_all`: the same of the final gather's diffuse light (`CS_FinalGather`'s output);
- `exposure`, `exposure_log2`: the exposure texel the emitters read (`PS_CalculateExposure`'s target);
- `k`: the first word of the 16-byte exposure buffer the light programs read;
- `adaptive`: each emitter on the adaptive path (mode bit 0x100), as set and index, selector (-1: it reads the world
  cache at its own place), base and the W the emitters' pass wrote; `none` when there is none.

Reference, the hotel room at 13:00 with ray tracing, phone up indoors: lit room 0.0020, gather room 0.0087, exposure
0.0215, the phone's W 0.25246.

## Results and cost

- **Accuracy:** against the ray-traced picture, indirect light per region is within about ±0.5 EV. This holds in
  interiors by day, at dusk and at night, and in the street by day and in the evening.
- **Cost:** about 1 ms a frame or less for the whole pass at 1920x1088 internal on an RDNA4 card. Lower render sizes
  cost less: reach and pixel distances scale with the render height.

## Known limits

- A few probes beside lamp discs in a room at night read too bright.
- Covered outdoor areas outside the title's interior mask (garages, tunnels, under covers) get the outdoor level.
- The lamps' projector textures are not read: a flat stand-in is used.
- There is no preset for weak cards yet (fewer rays, a smaller filter, fewer openings).
