# Launcher: console and profile

The launcher's Quality settings are two separate choices. Neither changes the other.

- **Console** is how the game looks: Series S, Series X, or PS5 Pro.
- **Profile** is how fast it runs: Optimized, Balanced or High Quality. The page shows **Custom** when the current
  values match no profile.

The code is `apps/larp-launcher/src/profiles.rs`. A profile is one row of `PROFILES`: a name, a tooltip and the
launcher settings it sets. A new profile is one more row and its text keys.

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
only on cards without ray queries; it is written to the game's `settings.ini` (`lighting`), where the `F10` menu's
**Lighting** row changes it too.

Nothing else is touched: frame generation, resolution, window mode, language, folders and key bindings stay. An existing
install keeps its values until a profile is chosen.

## Defaults

A new install, the launcher's **Default options** and **Restore built-in defaults** in the `F10` menu give the same
values (`play::fresh`). On a card of 7 GB or more, or one whose memory is not known, that is the 16 GB profile, with
DLSS Balanced where DLSS runs, else FSR Balanced. On a card under 7 GB it is what **Recommend for this PC** gives such a
card, but always at 30 FPS and with FSR 3.1:

| Setting | 7 GB or more, or not known | 5 to under 7 GB | under 5 GB |
|---|---|---|---|
| Upscaler mode | Balanced | Performance | Ultra Performance |
| Sharpening | 0.2 | 0.4 | 0.4 |
| Textures | 1 level down | 2 levels down | 2 levels down |
| World detail (LOD) | 0.5 | default | default |
| Draw distance | the game's own | 60% | 40% |
| Pedestrians and traffic | the game's own | 50% | 25% |
| Simple lighting | off | on | on |

The rest is the same on all: Series S, FSR 3.1, 30 FPS, borderless, no frame generation, the automatic streaming budget. The
memory is that of the card with the most of it, as Windows lists it. An existing `launcher.ini` is not changed by any
of this. A reset keeps the game folder, the language and the keys.

## Recommend for this PC

The recommendation goes by the PC's specs, not by a benchmark. It is shown with its reasons and applied only when asked.
The first row that fits gives the profile (`advise`):

| Card memory | Processor and RAM | Profile |
|---|---|---|
| not known | | Balanced |
| under 5 GB | | Optimized, lighter |
| 5 to under 7 GB | | Optimized |
| 7 to under 15 GB | 6 cores or fewer | Optimized |
| 7 to under 15 GB | more than 6 cores | Balanced |
| 15 GB or more | 8 cores or more and 24 GB of RAM or more | High Quality |
| 15 GB or more | otherwise | Balanced |

Then:

- A card under 5 GB has less memory than the game needs. Over Optimized it gets a draw distance of 40%, pedestrians and
  traffic at 25%, a frame-rate cap of 30, no frame generation and the upscaler's Ultra Performance mode, a third of each
  side of the picture.
- Under 16 GB of RAM, the profile is one step lighter.
- A card without mesh shaders (RX 5000 and older, GTX) gets a frame-rate cap of 30 and never High Quality.
- On a screen of 2160 lines or more, the upscaler is one mode lighter, but not below Performance.
- The console is Series X with High Quality, else Series S. PS5 Pro is a matter of taste and never suggested; where it is
  already chosen it stays on a card of 15 GB or more.

## Streaming budget

2500 MB is the lowest budget on a card of 5 GB or more, or one whose memory is not known (`play::budget_floor`). With
2000 the game's loads were refused for up to 36 seconds, and models and menus were missing. The list offers 2000 MB only
on a card under 5 GB, and so does the `F10` menu's. On the others a lower saved budget is shown as automatic, and PLAY sends `auto`; the same number
saved by the `F10` menu, which would go before `auto`, is taken out of `menu_style.ini` at PLAY. `play.log` says so
once. `larp.exe` has no such floor: `--stream-budget` and `LARP_STREAM_BUDGET` take any number.

## Credits

- Darner (GPL-3.0): Ultra Performance for cards under 5 GB, after its players' reports.
- AURIX RX (GPL-3.0): the card memory limits for textures, the RAM limits, the world of cards under 5 GB, the
  60/50/50 and 80/65/65 steps of draw distance, pedestrians and traffic, and Performance with 0.4 sharpening.
- PengVIn (GPL-3.0), after Hufflez's Linux build: where the game chooses the PS5 Pro preset, and the console values
  compared with.
