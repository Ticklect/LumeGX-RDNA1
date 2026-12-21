# lumegx_hero

The LumeGX front page, animated, for **egui 0.38 / eframe 0.38** (Rust 1.88+).

* **`HeroScene`**: the coast art as a "still but alive" cinemagraph. Palms sway with their
  ground shadows, clouds drift, the water ripples and glints, the wet road shimmers, heat
  haze and slow smoke wisps rise from the exhaust, and the two birds glide off, fade, and
  come back. Motion on/off fades out cleanly and then stops repainting entirely.
* **`LgxLogo`**: the LGX drawer (UME slides out from behind the L) and the eclipse-to-sun
  reveal, with the same curves and timings as the web prototypes.

## Using it

```toml
[dependencies]
lumegx_hero = { path = "../../crates/lumegx-hero" }   # default: embed-assets, CPU path
```

```rust
use lumegx_hero::{fonts, HeroScene, LgxLogo, LogoStyle};

struct Launcher { hero: HeroScene /* ... */ }

impl Launcher {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install(&cc.egui_ctx);                       // Poppins, Anton, Inter (OFL)
        Self { hero: HeroScene::coast().expect("hero assets") }
    }
}

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        // the hero: any rect; the front page uses 1140x447 under a 58 px header
        let rect = egui::Rect::from_min_size(ui.max_rect().min + egui::vec2(0.0, 58.0), egui::vec2(ui.max_rect().width(), 447.0));
        self.hero.paint(ui, rect);                           // paints only, allocates nothing

        // the logo (rests as LGX, opens on hover)
        LgxLogo::new("nav").style(LogoStyle::EclipseToSun).font_size(21.0).icon_size(32.0).gap(7.0).show(ui);
    }
}
```

### Key API

| | |
|---|---|
| `HeroScene::coast()` / `HeroScene::new(HeroAssets::from_dir(path)?)` | build from the embedded art, or from a folder with a `manifest.json` |
| `hero.paint(ui, rect)` / `hero.show(ui)` | draw into a rect / allocate the available space |
| `hero.set_motion(on, ctx)`, `hero.motion()`, `.with_motion(false)` | motion switch (fades over `tuning.fade_secs`, then no more repaints) |
| `hero.tuning: MotionTuning` | amplitudes per effect (`palms`, `clouds`, `water`, `road`, `heat`, `smoke`, `glint`, `shadows`, `birds`), `intensity`, `fps` |
| `hero.framing` | `Framing::FrontPage` (fit height, hug right edge, as in the mockup) or `Framing::Cover { focus }` |
| `hero.scrims` | the left darkening, bottom fade and background colour (`Scrims::NONE` to turn them off) |
| `hero.enable_wgpu(rs, GpuOptions)`, `hero.set_wgpu(bool)` | with the `wgpu` feature: turn the shader path on, or switch paths at runtime |
| `LgxLogo::new(id).style(..).font_size(..).trigger(Trigger::Hover / Manual(bool)).motion(bool).show(ui)` | the logo widget |
| `LgxLogo::play(ctx, id, style)` | the prototype's intro: rest, open at 0.6 s, close at 3.4 s |
| `logo::paint_sun(painter, rect, opacity, scale)` | the striped sun on its own (vector, crisp at any size) |

For reduced motion, start with `HeroScene::coast()?.with_motion(false)` and pass `.motion(false)`
to `LgxLogo`; the logo then switches state without animating.

## Feature flags

* `embed-assets` (default): bakes the coast art, masks and fonts into the binary (about
  1.6 MB). Turn it off to load from disk with `HeroAssets::from_dir` and register your own
  fonts (families `fonts::WORDMARK`, `fonts::TITLE`, `fonts::UI`; anything missing falls back
  to egui's default font instead of panicking).
* `wgpu` (off by default): adds `enable_wgpu` and a small WGSL shader (`src/hero.wgsl`) that
  warps the art per pixel (palms, clouds, water, road, heat) in one draw call. Without it,
  which is how the launcher runs (eframe on **glow**), the CPU path does the same warps with
  egui meshes.

With `wgpu`, `GpuOptions` must match your renderer: `msaa_samples` =
`NativeOptions::multisampling` (1 if unset) and `depth_format` = `Some(..)` only if you set
`NativeOptions::depth_buffer`.

## Performance notes

* While motion is on, the scene asks for repaints at `tuning.fps` (30 by default) and only
  while its rect is visible. When motion is off, or the window is hidden or scrolled away,
  it requests nothing, so an idle launcher draws nothing.
* CPU path: about 16,500 triangles and **0.2 ms** of CPU per frame for the 1140x447 hero
  (measured in a release build). Grids are rebuilt only when the rect or DPI changes.
* GPU path: one full-rect draw with two texture reads per pixel; the art is uploaded once
  with mipmaps (about 8 MB of VRAM), and the CPU only builds the small overlays (birds,
  smoke, glint, shadows).
* Text galleys for the logo are cached by egui; the logo repaints only while it animates.

## Assets and the layer manifest

`assets/coast/` (cut from the original coast art):

| file | what it is |
|---|---|
| `coast_base.jpg` | the art with the two painted birds removed |
| `bird_1.png`, `bird_2.png` | RGBA bird cutouts; their home positions are in the manifest |
| `mask_palms.png` | sway weight: frond tips 1, crowns less, trunks and buildings 0 |
| `mask_clouds.png` | sky that drifts; zero on the skyline, low on the sun disc |
| `mask_water.png` | ripple area; zero on the car, the railing and the palm trunk |
| `mask_road.png` | wet road shimmer area; zero on the car |
| `mask_car.png` | the car (used to cut the others) |
| `mask_taillights.png` | taillight bars (for the optional idle pulse, off by default) |
| `manifest.json` | sizes, regions, bird homes, exhaust anchors `[[762,697],[1010,697]]`, sun glint, palm shadow leaves, framing |

All coordinates are pixels of the 1672x941 art. Masks are half resolution. To prepare other
art (for example Airwaves), copy the folder, edit the masks and the manifest, and load it
with `HeroAssets::from_dir`.

## What was verified

* `cargo build` and `cargo test` (curves, motion fields, asset loading).
* The CPU path inside the launcher on Windows (eframe on glow): palms, clouds, water, road,
  exhaust, birds and glint move, with the car and skyline still.
* Not verified: the `wgpu` path inside the launcher, which does not use it.

Fonts: Poppins, Anton and Inter, SIL Open Font License 1.1 (see `assets/fonts/OFL-*.txt`).
