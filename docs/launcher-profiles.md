# Launcher: console and profile

The launcher's Quality settings are two separate choices. Neither changes the other.

- **Console** is how the game looks: Series S, Series X, or PS5 Pro.
- **Profile** is how fast it runs: Optimized, Balanced or High Quality. The page shows **Custom** when the current
  values match no profile.

The code is `apps/larp-launcher/src/profiles.rs`. A profile is one row of `PROFILES`: a name, a tooltip and the
launcher settings it sets. A new profile is one more row and its text keys.

New here, or on an RX 5000 card? Read [First run: quality settings, explained](first-run-quality.md) first: what
each setting costs the picture, and what frame rate to honestly expect.

## Console

PS5 Pro is the graphics preset of that name in the game's own files, run as a Series X (`larp.exe run --console
ps5-pro`). Some of its options are held at the Series X's values, in the game's `settings.ini`:

| Option | Value | When |
|---|---|---|
| `rt_local_shadows` | low | always: the lamps' ray-traced shadows are unfinished in this version of the game |
| `local_shadow_quality` | high | always |
| `bvh_quality` | high | on a card without ray queries |
| `rt_directional_shadows` | low | on a card without ray queries |
| `rt_lod_light_shadows` | off | on a card without ray queries |

The launcher records what it wrote in its own key `title_options`. Choosing another console sets those options, and no
others, back to `default`. An option changed in F10 since is the player's and is left alone.

## Profiles

The names state the quality cost, because a name like the old **Optimized** read as a free
speed-up: it is the profile with the deepest picture cuts. Display names only — profile ids,
setting keys and stored values are unchanged, so an existing `launcher.ini` detects as the same
profile as before.

| Display name | Was | Quality cost vs the fullest settings |
|---|---|---|
| Fast · picture cuts | Optimized | Performance upscaler (sharpening masks, not restores), textures −1 (−2 under 7 GB), draw 60%, crowd/traffic 50%, simple lighting without ray tracing |
| Balanced · smaller world | Balanced | Balanced upscaler (not native), draw 80%, crowd/traffic 65%; textures full only at 9 GB+, else −1/−2 |
| High Quality · heaviest | High Quality | Native upscaler, draw 125% (150% exists), crowd/traffic 100%; textures full only at 9 GB+; the console chosen apart still sets the base look |

The console names (Series S / Series X / PS5 Pro) are the title's own presets, kept as-is;
**PS5 Pro** does not deliver all of that preset — lamp shadows always stay at Series X values,
and on a card without ray queries the other ray-traced shadows do too (see Console above).
The one-click **16 GB · 4 cores — lower picture** preset likewise cuts quality (Series S,
Balanced upscaler, LOD 0.5, textures −1, 30 FPS, frame generation off) and additionally pins
FSR 3.1, sets the DLSS network to Model E and turns async compute off; its confirmation says so.

| Setting | Optimized | Balanced | High Quality |
|---|---|---|---|
| Upscaler mode | Performance | Balanced | Native |
| FSR version | newest | newest | newest |
| Sharpening | 0.4 | 0.2 | 0.2 |
| Frame-rate cap | 60 | 40 | 60 |
| Textures | 1 level down | full | full |
| Streaming budget | auto | auto | auto |
| World detail (LOD) | default | default | default |
| Draw distance | 60% | 80% | 125% |
| Pedestrians and traffic | 50% | 65% | 100% |
| Simple lighting | on | off | off |

Two values follow the PC:

- **Upscaler:** DLSS on an NVIDIA card that has it, else the family already chosen if it still runs, else FSR, DLSS or
  XeSS, whichever is there first. The FSR version is set only with FSR. With no upscaler, the upscaler, its version and
  the sharpening are left as they are.
- **Textures** are never fuller than the card allows: one level down under 9 GB or when the memory is not known, two
  under 7 GB.

World detail stays at default because an explicit `lod_scale` wins over the draw distance. Simple lighting has an effect
only on cards without ray queries (`LARP_SCREEN_PROBES_LIGHT`).

Nothing else is touched: frame generation, resolution, window mode, language, folders and key bindings stay. An existing
install keeps its values until a profile is chosen.

## Recommend for this PC

The recommendation goes by the PC's specs, not by a benchmark. It is shown with its reasons and applied only when asked.
The first row that fits gives the profile (`advise`):

| Card memory | Processor and RAM | Profile |
|---|---|---|
| not known | | Balanced |
| under 7 GB | | Optimized |
| 7 to under 15 GB | 6 cores or fewer | Optimized |
| 7 to under 15 GB | more than 6 cores | Balanced |
| 15 GB or more | 8 cores or more and 24 GB of RAM or more | High Quality |
| 15 GB or more | otherwise | Balanced |

Then:

- Under 16 GB of RAM, the profile is one step lighter.
- A card without mesh shaders (RX 5000 and older, GTX) gets a frame-rate cap of 30 and never High Quality.
- On a screen of 2160 lines or more, the upscaler is one mode lighter.
- The console is Series X with High Quality, else Series S. PS5 Pro is a matter of taste and never suggested; where it is
  already chosen it stays on a card of 15 GB or more.

## Credits

- AURIX RX (GPL-3.0): the card memory limits for textures, the RAM limits, the
  60/50/50 and 80/65/65 steps of draw distance, pedestrians and traffic, and Performance with 0.4 sharpening.
- PengVIn (GPL-3.0), after Hufflez's Linux build: where the game chooses the PS5 Pro preset, and the console values
  compared with.
