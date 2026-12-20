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
| `LARP_PROBE_OPENING_PLANE=1` | off | An opening covered at its own plane (a curtain, a blind, a shut door: most of 3 x 3 points over its face solid in the occupancy grid) gives no light. `LARP_PROBE_OPENING_LOG=1` logs each opening's points. |

The set is made of these parts:
- the probe pass's hygiene: cut reset, kept means expiring, sun clamp, non-finite scrub, true
  exposure scale, reprojection, ray jitter, time-based easing;
- the loop break inside;
- the sky cube and the sky term;
- the lamps' level;
- the openings and their solid-angle fill; with `LARP_PROBE_OPENING_PLANE=1`, openings covered at their own plane left out;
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
