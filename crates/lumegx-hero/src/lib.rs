//! # lumegx_hero
//!
//! The LumeGX launcher's animated front page for egui:
//!
//! * [`HeroScene`]: the coast art as a "still but alive" cinemagraph (palms sway with
//!   their ground shadows, clouds drift, water ripples and glints, the wet road shimmers,
//!   heat and slow smoke rise from the exhaust, two birds glide and loop).
//!   Runs on egui shapes alone, or with a small WGSL shader for per-pixel warps
//!   (feature `wgpu`, on by default).
//! * [`LgxLogo`]: the LGX drawer and the eclipse-to-sun reveal.
//!
//! ```no_run
//! # struct App { hero: lumegx_hero::HeroScene }
//! # impl App {
//! fn new(cc: &eframe::CreationContext<'_>) -> App {
//!     lumegx_hero::fonts::install(&cc.egui_ctx);
//!     let mut hero = lumegx_hero::HeroScene::coast().expect("hero assets");
//!     if let Some(rs) = cc.wgpu_render_state.as_ref() {
//!         hero.enable_wgpu(rs, Default::default());
//!     }
//!     App { hero }
//! }
//! fn ui(&mut self, ui: &mut egui::Ui) {
//!     let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(1140.0, 447.0));
//!     self.hero.paint(ui, rect);
//!     lumegx_hero::LgxLogo::new("nav").style(lumegx_hero::LogoStyle::EclipseToSun).show(ui);
//! }
//! # }
//! ```

pub mod assets;
pub mod easing;
pub mod fonts;
#[cfg(feature = "wgpu")]
pub mod gpu;
pub mod hero;
pub mod logo;
pub mod motion;

pub use assets::{AssetError, HeroAssets};
#[cfg(feature = "wgpu")]
pub use gpu::GpuOptions;
pub use hero::{Framing, HeroScene, Scrims};
pub use logo::{LgxLogo, LogoStyle, Trigger};
pub use motion::MotionTuning;
