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
| `LARP_PROBE_OCC_START=0` | on | A probe inside whose own cell of the occupancy grid is filled by something before the wall looks for the openings from the air before that, not from inside it (every way blocked: a dark patch of the cell's shape), and from five places about it, so no shadow has a cell's edges. |
| `LARP_PROBE_OCC_THIN=0` | on | In a room, what is narrower than some 0.3 m (a stud, a rail) marks no cell of the occupancy grid. Simple lighting has it too. |
| `LARP_PROBE_OPENING_PLANE=0` | on | An opening covered at its own plane (a curtain, a blind, a shut door: most of 3 x 3 points over its face solid in the occupancy grid) gives no light. `LARP_PROBE_OPENING_LOG=1` logs each opening's points. |
| `LARP_PROBE_WORLD_CACHE` | on (`0` or `off` leaves it out) | One light store for our probes' rays and the phone's screen (below). Off, the phone's screen has no correction at all. `LARP_PROBE_WORLD_CACHE_LOG=1` logs what it holds and answered once a second. |
| `LARP_LIGHT_SCORE=1` | off | Once a second the room's light as numbers in the log, ray tracing on or off (below). |
| `LARP_SCREEN_PROBES_LIGHT=simple` | `normal` | Simple lighting in place of the trace and the rest of the set but the sky term (below); also the `F10` `lighting` row. |

The set is made of these parts:
- the probe pass's hygiene: cut reset, kept means expiring, sun clamp, non-finite scrub, true
  exposure scale, reprojection, ray jitter, time-based easing;
- the loop break inside;
- the sky cube and the sky term;
- the lamps' level, held steady and capped against single probes by a lamp (`LARP_PROBE_STEADY_LEVEL`,
  `LARP_PROBE_LAMP_OUTLIER`);
- in rooms, and by night outside, the light kept by its place in the world for the rays that reach nothing on screen
  (`LARP_PROBE_KEPT_LIGHT`);
- by night the street's level from its surfaces up to 40 m off, where that is brighter (`LARP_PROBE_STREET_LIGHT`);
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
- `CS_ScreenProbes_ActivateProbes`: places the probes. Its records are read, nothing is taken from its dispatch: the
  title records it in another list than the programs after it, so either can be recorded first.
- `CS_ScreenProbes_Inject` and `CS_ScreenProbes_RadianceSpatialFilter`: our light is written in their place. Depth,
  camera, records and frame constants come from the second one's own tables.
- The first program that binds the title's lamps, and the tiled light list: the lamps' level.
- `CS_FinalGather` and `CS_ScreenProbes_TemporalResolve`: the G-buffer colour and last frame's light.
- `CS_RayMiss`: the title's sky cube. Without it interiors fall dark; the log warns when the set sees no cube.
- `VS_BlitInteriorStencilQuads`: the room's openings.

## One light store (`LARP_PROBE_WORLD_CACHE`, on)

Besides the screen probes the title keeps a world light cache: 5 levels of 32 x 32 x 32 cells about the camera, each
cell with a probe of L2 SH, filled by its own trace of the screen probes. Without ray queries that trace is left out,
so the cache holds only a few sky-lit probes: the emitters that read it at their own place (the phone's screen) fall to
their floor indoors, and the room's probes had no store of their own for what lies off screen.

With the switch one store of ours, laid out as the title's cache's window (its levels and cells, from its constants),
carries the light for both:
- after our trace, every cell of the window on screen near one of our probes inside a room takes that probe's light
  (its hemisphere, the other half its mean) as L2 SH, blended into what its slot holds by a tenth a frame (at 30 frames
  a second: about the title's own resolve's 16 frames, so a frame's jittered rays do not swing it, and a light turned
  on shows within a second). A slot a cell, at the cell's place in the world, tagged with that place and the frame it
  was last written: off screen it keeps its light for 30 s, then holds nothing, so light from before a change is not
  replayed for ever. Outside nothing is written;
- only with `LARP_PROBE_KEPT_LIGHT=0`: the probes' rays inside that reach nothing on screen read the store: the last cell holding light along the ray
  before the occupancy grid's first solid cell (up to 8 cells of the finest level), times the room's mean colour, in
  place of the room's level. Where the store holds nothing that way, the room's level as before but without the
  openings' fill (the store carries what the room's surfaces send each other). A ray inside leaves the room only by
  an opening (the openings' lights, with their plane test, and the exits on screen), not through 15 m of empty grid;
- after `LightMixOutputCS_Scene_Emitters`, each adaptive emitter inside a room (the phone's screen) gets the W the
  title's own rule gives the store's light about its place, every frame (the mean of the held cells 2 to 3 m off
  it, at the room's scale: the cells right at it hold the emitter's own screen, the hand and the body; with none
  held, the room's mean): the title's curve `x = L / (L E + 1)` and its toe over white 50 / 2200, with its own constants and exposure
  texel, times the modulation the title worked out. Outside, or where the title lit the emitter above its floor
  itself, the title's W stays. The title's cache is not written.

The loop probe -> store -> probe cannot brighten the room: the store answers only rays that reached nothing on screen,
and passes on the room's mean colour (at most 0.8) of what it holds, so each turn of the loop keeps less than it got and
the light settles below what the hits and openings give over 1 minus that colour (a card test runs the loop).

The store's SH is the title's cache's units, the scene's radiance / 8; our probes' light is x 1/k, so a cell takes ours
x k / 8.

## Simple lighting (`LARP_SCREEN_PROBES_LIGHT=simple`, off)

In place of the trace and the rest of the set. Diffuse light only. The `F10` menu's **Lighting** row and the
launcher's **Simple lighting** switch choose it, both through `lighting` in the game's `settings.ini`; the variable goes
before them and fixes the row (with ray queries none of them does anything).

The row changes the light while the game runs. Each light has its own programs and buffers, all made at the start, the
chosen one's first; a choice made before the other's are ready waits for them under the shader notice. At the first trace
after a change what the light kept (rooms, places, sky, light store) is zeroed and the trace starts as after a camera cut,
so it settles over the next frames. The occupancy grid holds places only and is shared. The light not drawn holds some 14
to 26 MB of graphics memory.
- **Outside by day** a probe's light depends on the place, not on where the camera looks: the set's sky term without the
  rays on screen. A direction the occupancy grid leaves open takes the title's sky cube that way (its sun held), one that
  is blocked the ground's bounce times the colour of the surfaces about the probe. Each probe looks 16 ways a frame,
  somewhere else within each of them the next.
- **In rooms, and outside by night**, a probe takes the light of the air about it. The air is two grids of 32 x 32 x 16
  places about the camera, 0.5 m and 1 m apart. A place looks 64 ways through the occupancy grid, a quarter of the places
  each frame, and keeps the light on a surface facing each of six sides; a way takes the light last kept for the surface
  it ends on. A probe blends the 4 x 4 x 4 places about it that no wall parts from it, so the light on a plain wall has no
  edge where the grid's cells have one. (Looking from the wall itself did: where a fan or a beam filled the cell
  before the wall, every way ended in it, a dark patch of the cell's shape.) Past 14 m a probe takes the mean.
  Every frame a pixel of each 16 x 16 on screen puts last frame's colour of its surface into that surface's place: a
  cell of the occupancy grid (0.5 m) and the side it faces, so the two sides of a wall are apart. A place keeps its light
  while it is off screen, for two minutes. The player's figure, people and vehicles are not kept, and a small bright
  thing (a lamp's bulb, a sign) counts for little of its cell. A
  direction whose end no camera has seen takes half of what lies beyond one of the room's openings where it goes through
  one (so a window behind the camera since the start lights the room), else the mean of the place's others and of the probes; one that is open takes the sky outside, and what lies beyond the window
  inside. A probe takes 0.9 of what is kept, so its own light coming round cannot grow. Between day and night outside, the
  two ways are blended by the cube's sky level, as the reflections' fill is.
- **A lamp switched off (or on)**: where the surfaces in view change by a fifth or more on the mean from one frame to the
  next, and stay so for four ticks of 1/30 s, what is kept off screen from before is no longer read.

The light store stays on with it. Simple lighting writes every probe's texels and mean as the trace does, so after it
the store takes the probes' light on screen inside a room, keeps it off screen, and gives the adaptive emitters (the
phone's screen) their W every frame as above. The store's answer to rays that reach nothing on screen belongs to the
trace and is not used: simple lighting has no rays. The light it keeps by place is a buffer of its own (13.7 MB), made only
with it.

## The light score (`LARP_LIGHT_SCORE=1`, off)

A diagnostic that works with ray tracing on as well as off, so the set's picture and the title's traced one are read
the same way. Once a second the log's `light score` line gives:
- `lit_room`, `lit_all`: the luminance medians of the lit scene (the tiled light's first target, linear as stored,
  the scene's light x 1/k), left third and whole frame, at 64 x 36 points;
- `gather_room`, `gather_all`: the same of the final gather's diffuse light (`CS_FinalGather`'s output);
- `exposure`, `exposure_log2`: the exposure texel the emitters read (`PS_CalculateExposure`'s target);
- `k`: the first word of the 16-byte exposure buffer the light programs read;
- `adaptive`: each emitter on the adaptive path (mode bit 0x100), as set and index, selector (-1: it reads the world
  cache at its own place), base, its W (with the store, the one ours gave it) and `L`, the light the store gave it at
  its curve's input (the scene's luminance; -1 outside, where the title's W stays; `-` without the store); `none`
  when there is none. On the curve at exposure 0.0215 and base 50, W 0.25246 is L 2.07.

Reference, the hotel room at 13:00 with ray tracing, phone up indoors: lit room 0.0020, gather room 0.0087, exposure
0.0215, the phone's W 0.25246.

## Results and cost

- **Accuracy:** against the ray-traced picture, indirect light per region is within about ±0.5 EV. This holds in
  interiors by day, at dusk and at night, and in the street by day and in the evening.
- **Cost:** about 1 ms a frame or less for the whole pass at 1920x1088 internal on an RDNA4 card. Lower render sizes
  cost less: reach and pixel distances scale with the render height.

## The title's settings

What the set takes from the title follows the title's settings:
- **Global illumination quality** sets the probes: a tile of 32 pixels with 4 probes (low, medium, high), or of 8
  pixels with one (ultra). The title's low has 2, a saving on rays that are not traced here: light in shade flickered with
  them, so low gets the medium's (`LARP_GI_LOW_TITLE=1`: 2 again). The pass takes the grid from the title's count of probes and the render size, at every size:
  more than 65,535 probes (ultra from about 2560 x 1440) go to the card in rows, and the probe filter's buffer grows with
  them, up to 131,072 probes; past that, unfiltered, and the log says so.
- **Render size**: the lamps' level is taken at every size. The list of lamps and their shadow masks are known by the
  programs that make them, not by a size.
- **Local shadow quality, ray-traced local shadows**: the title makes the shadow masks with one of seven programs; the
  set knows each. A mask not made in the last two frames is not read.
- **Upscaler off**: the title's own upscaler makes the picture, and last frame's light for the bounce is kept from
  there.
- The log says the light, shadow and sun settings in force once a change: `the light settings in force`, a `*` at what
  the player set.

## Known limits

- A few probes beside lamp discs in a room at night read too bright.
- Covered outdoor areas outside the title's interior mask (garages, tunnels, under covers) get the outdoor level.
- The lamps' projector textures are not read: a flat stand-in is used.
- There is no preset for weak cards yet (fewer rays, a smaller filter, fewer openings).
