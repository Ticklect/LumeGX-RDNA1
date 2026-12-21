//! The animated hero: the coast art with cinemagraph motion.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use egui::epaint::{Mesh, Vertex};
use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions, Ui, Vec2};

use crate::assets::{HeroAssets, Mask};
use crate::easing::{CubicBezier, Timing, Tween};
use crate::motion::{self, MotionTuning};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How the art is placed inside the rect you give [`HeroScene::paint`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Framing {
    /// The launcher front page: the art fills the height and hugs the right edge, framed
    /// exactly as in the web mockup (1140x447 hero). Extra width on the left shows the
    /// background colour under the left scrim.
    FrontPage,
    /// Cover the whole rect, keeping `focus` (0..1 in the art) as close to the centre as fits.
    Cover { focus: Vec2 },
}

/// The darkening layers the front page puts over the art so text stays readable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scrims {
    /// Fill behind the art.
    pub background: Color32,
    /// Left-to-right darkening behind the title block (rgba(12,8,34,.55) -> 0 at 480 px).
    pub left: bool,
    /// Height of the fade into `bottom_color` at the bottom edge, in reference px (46 on the front page).
    pub bottom: f32,
    pub bottom_color: Color32,
}

impl Default for Scrims {
    fn default() -> Self {
        Self {
            background: Color32::from_rgb(0x0D, 0x09, 0x21),
            left: true,
            bottom: 46.0,
            bottom_color: Color32::from_rgb(0x0F, 0x0D, 0x18),
        }
    }
}

impl Scrims {
    pub const NONE: Self = Self { background: Color32::BLACK, left: false, bottom: 0.0, bottom_color: Color32::BLACK };
}

/// Art-to-screen mapping for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// Screen position of art pixel (0, 0).
    pub origin: Pos2,
    /// Points per art pixel.
    pub scale: f32,
    /// Points per reference-hero px (for scrims and sizes given in hero px).
    pub ref_scale: f32,
}

impl Placement {
    #[inline]
    pub fn to_screen(self, p: Vec2) -> Pos2 {
        self.origin + p * self.scale
    }
    #[inline]
    pub fn to_art(self, s: Pos2) -> Vec2 {
        (s - self.origin) / self.scale
    }
}

struct Textures {
    base: Option<TextureHandle>,
    birds: Vec<TextureHandle>,
    taillights: Option<TextureHandle>,
}

/// A precomputed grid for one warped layer (rebuilt when the layout changes).
#[derive(Default)]
struct Grid {
    cols: usize,
    rows: usize,
    pos: Vec<Pos2>,
    art: Vec<Vec2>,
    w0: Vec<f32>,
    w1: Vec<f32>,
}

#[derive(Default)]
struct GridCache {
    key: Option<(Rect, Rect, u32)>,
    base: Grid,
    water: Grid,
    road: Grid,
    heat: Vec<Grid>,
}

/// The animated front-page hero. Create once, call [`HeroScene::paint`] every frame.
pub struct HeroScene {
    assets: Arc<HeroAssets>,
    /// Effect amplitudes; change freely at runtime.
    pub tuning: MotionTuning,
    pub framing: Framing,
    pub scrims: Scrims,
    id: u64,
    motion_on: bool,
    amp: Tween,
    scene_t: f64,
    last_time: Option<f64>,
    textures: Option<Textures>,
    grids: GridCache,
    #[cfg(feature = "wgpu")]
    gpu: bool,
    #[cfg(feature = "wgpu")]
    gpu_ready: bool,
}

impl HeroScene {
    pub fn new(assets: Arc<HeroAssets>) -> Self {
        Self {
            assets,
            tuning: MotionTuning::default(),
            framing: Framing::FrontPage,
            scrims: Scrims::default(),
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            motion_on: true,
            amp: Tween::at(1.0),
            scene_t: 0.0,
            last_time: None,
            textures: None,
            grids: GridCache::default(),
            #[cfg(feature = "wgpu")]
            gpu: false,
            #[cfg(feature = "wgpu")]
            gpu_ready: false,
        }
    }

    /// The coast hero with its layers baked into the binary.
    #[cfg(feature = "embed-assets")]
    pub fn coast() -> Result<Self, crate::AssetError> {
        Ok(Self::new(HeroAssets::coast()?))
    }

    pub fn assets(&self) -> &Arc<HeroAssets> {
        &self.assets
    }

    /// Use the per-pixel WGSL path for the warps (water, heat, road, palms, clouds).
    /// Call once at startup with your app's render state, e.g. `cc.wgpu_render_state`.
    /// Returns `false` (and keeps the CPU path) if the GPU resources could not be made.
    #[cfg(feature = "wgpu")]
    pub fn enable_wgpu(&mut self, render_state: &egui_wgpu::RenderState, options: crate::gpu::GpuOptions) -> bool {
        match crate::gpu::install(render_state, &self.assets, self.id, options) {
            Ok(()) => self.gpu_ready = true,
            Err(e) => log_warn(&e),
        }
        self.gpu = self.gpu_ready;
        self.gpu
    }

    /// Switch between the shader and the CPU path at runtime (for comparison).
    /// Turning it on only works after a successful [`Self::enable_wgpu`].
    pub fn set_wgpu(&mut self, on: bool) {
        #[cfg(feature = "wgpu")]
        {
            self.gpu = on && self.gpu_ready;
        }
        #[cfg(not(feature = "wgpu"))]
        let _ = on;
    }

    /// Whether the GPU path is in use.
    pub fn uses_wgpu(&self) -> bool {
        #[cfg(feature = "wgpu")]
        {
            self.gpu
        }
        #[cfg(not(feature = "wgpu"))]
        {
            false
        }
    }

    pub fn motion(&self) -> bool {
        self.motion_on
    }

    /// Turn the motion on or off. Off fades everything to the still painting over
    /// `tuning.fade_secs`, then stops animating and stops asking for repaints.
    pub fn set_motion(&mut self, on: bool, ctx: &egui::Context) {
        if on == self.motion_on {
            return;
        }
        self.motion_on = on;
        let now = ctx.input(|i| i.time);
        let ease = if on { CubicBezier::EASE_OUT } else { CubicBezier::EASE_IN_OUT };
        self.amp.retarget(if on { 1.0 } else { 0.0 }, now, Timing::new(self.tuning.fade_secs, 0.0, ease));
        ctx.request_repaint();
    }

    /// Start with motion off and no fade (e.g. when the OS asks for reduced motion).
    pub fn with_motion(mut self, on: bool) -> Self {
        self.motion_on = on;
        self.amp.snap(if on { 1.0 } else { 0.0 });
        self
    }

    /// Scene time in seconds (only advances while motion is on).
    pub fn time(&self) -> f64 {
        self.scene_t
    }

    /// Jump the scene clock, e.g. for screenshots.
    pub fn set_time(&mut self, t: f64) {
        self.scene_t = t;
    }

    /// Allocate all available space and paint the hero there.
    pub fn show(&mut self, ui: &mut Ui) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        self.paint(ui, rect);
        response
    }

    pub(crate) fn placement(&self, rect: Rect) -> Placement {
        let size = self.assets.size();
        let f = &self.assets.manifest.framing;
        let [rw, rh] = f.ref_size;
        let [ix, iy, iw, _ih] = f.image_rect;
        match self.framing {
            Framing::FrontPage => {
                let k = rect.height() / rh;
                let scale = iw / size.x * k;
                // keep the reference hero's right edge on the rect's right edge
                let ref_left = rect.right() - rw * k;
                Placement { origin: pos2(ref_left + ix * k, rect.top() + iy * k), scale, ref_scale: k }
            }
            Framing::Cover { focus } => {
                let scale = (rect.width() / size.x).max(rect.height() / size.y);
                let shown = size * scale;
                let want = rect.center() - vec2(focus.x * shown.x, focus.y * shown.y);
                let min = rect.max - shown;
                let origin = pos2(want.x.clamp(min.x, rect.min.x), want.y.clamp(min.y, rect.min.y));
                Placement { origin, scale, ref_scale: scale * iw / size.x }
            }
        }
    }

    fn ensure_textures(&mut self, ctx: &egui::Context, need_base: bool) {
        let opts = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };
        let a = &self.assets;
        let tex = self.textures.get_or_insert_with(|| Textures {
            base: None,
            birds: a
                .birds
                .iter()
                .enumerate()
                .map(|(i, b)| ctx.load_texture(format!("lumegx_hero_{}_bird{i}", self.id), b.to_color_image(), TextureOptions::LINEAR))
                .collect(),
            taillights: a
                .taillights
                .as_ref()
                .map(|(img, _)| ctx.load_texture(format!("lumegx_hero_{}_tail", self.id), img.to_color_image(), opts)),
        });
        if need_base && tex.base.is_none() {
            tex.base = Some(ctx.load_texture(format!("lumegx_hero_{}_base", self.id), a.base.to_color_image(), opts));
        }
    }

    /// Paint the hero into `rect` (nothing is allocated; use [`Self::show`] for that).
    pub fn paint(&mut self, ui: &Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let now = ui.input(|i| i.time);
        let dt = self.last_time.map_or(0.0, |l| (now - l).clamp(0.0, 0.1));
        self.last_time = Some(now);
        let amp = self.amp.value(now).clamp(0.0, 1.0);
        let animating = amp > 0.0 || !self.amp.is_done(now);
        if animating {
            self.scene_t += dt;
        }
        let visible = ui.is_rect_visible(rect);
        if animating && visible {
            let fading = !self.amp.is_done(now);
            if fading {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f32(1.0 / self.tuning.fps.max(1.0)));
            }
        }
        if !visible {
            return;
        }

        let gpu = self.uses_wgpu();
        self.ensure_textures(&ctx, !gpu);
        let painter = ui.painter_at(rect);
        let pl = self.placement(rect);
        let t = self.scene_t as f32;
        let k = amp * self.tuning.intensity;

        painter.rect_filled(rect, 0.0, self.scrims.background);

        // 1. The art, with the warps (palms, clouds, water, road, heat).
        #[cfg(feature = "wgpu")]
        if gpu {
            let cb = crate::gpu::HeroCallback::new(self.id, &self.assets, pl, rect, ui.clip_rect(), t, k, &self.tuning);
            painter.add(egui_wgpu::Callback::new_paint_callback(rect.intersect(ui.clip_rect()), cb));
        }
        if !gpu {
            self.paint_cpu_warps(&painter, rect, pl, t, k);
        }

        // 2. Light and air on top.
        self.paint_taillights(&painter, pl, t, k);
        self.paint_shadows(&painter, pl, t, k);
        self.paint_glint(&painter, pl, t, k);
        self.paint_smoke(&painter, pl, t, k);
        self.paint_birds(&painter, pl, t, amp);

        // 3. Front-page scrims and the soft left edge of the art.
        self.paint_scrims(&painter, rect, pl);
    }

    // ------------------------------------------------------------------ CPU warps

    fn rebuild_grids(&mut self, rect: Rect, pl: Placement, ppp: f32) {
        let a = &self.assets;
        let art = Rect::from_min_size(pl.origin, a.size() * pl.scale);
        let draw = rect.intersect(art);
        let key = (rect, draw, ppp.to_bits());
        if self.grids.key == Some(key) {
            return;
        }
        self.grids.key = Some(key);
        let step = 14.0;
        self.grids.base = make_grid(draw, step, step, pl, [a.palms.as_ref(), a.clouds.as_ref()]);
        let row = (1.6_f32).max(1.0 / ppp);
        let region = |name: &str| a.region(name).map(|r| Rect::from_min_max(pl.to_screen(r.min.to_vec2()), pl.to_screen(r.max.to_vec2())).intersect(draw));
        self.grids.water = region("water").filter(|r| r.is_positive()).map_or_else(Grid::default, |r| make_grid(r, 22.0, row, pl, [a.water.as_ref(), None]));
        self.grids.road = region("road").filter(|r| r.is_positive()).map_or_else(Grid::default, |r| make_grid(r, 22.0, row, pl, [a.road.as_ref(), None]));
        self.grids.heat = a
            .manifest
            .exhaust
            .iter()
            .map(|e| {
                let c = vec2(e[0], e[1]);
                let r = Rect::from_min_max(pl.to_screen(c + vec2(-80.0, -95.0)), pl.to_screen(c + vec2(80.0, 25.0))).intersect(draw);
                let mut g = if r.is_positive() { make_grid(r, 6.0, row, pl, [None, None]) } else { Grid::default() };
                for (w, p) in g.w0.iter_mut().zip(&g.art) {
                    *w = motion::heat_weight(*p, c);
                }
                g
            })
            .collect();
    }

    fn paint_cpu_warps(&mut self, painter: &Painter, rect: Rect, pl: Placement, t: f32, k: f32) {
        let ppp = painter.ctx().pixels_per_point();
        self.rebuild_grids(rect, pl, ppp);
        let size = self.assets.size();
        let Some(tex) = self.textures.as_ref().and_then(|t| t.base.as_ref()).map(|t| t.id()) else { return };
        let tu = &self.tuning;

        // base layer: low-frequency sway for palms and clouds, applied to UVs
        let (ap, ac) = (tu.palms * k, tu.clouds * k);
        painter.add(grid_mesh(&self.grids.base, tex, size, |p, w0, w1| {
            let mut d = Vec2::ZERO;
            if w0 > 0.002 {
                d += motion::palm_offset(p, t, ap) * w0;
            }
            if w1 > 0.002 {
                d += motion::cloud_offset(p, t, ac) * w1;
            }
            (d, 1.0)
        }));
        if k <= 0.0 {
            return;
        }
        // fine ripples as masked overlays of the same art
        let aw = tu.water * k;
        painter.add(grid_mesh(&self.grids.water, tex, size, |p, w, _| (motion::water_offset(p, t, aw), w)));
        let ar = tu.road * k;
        painter.add(grid_mesh(&self.grids.road, tex, size, |p, w, _| (motion::road_offset(p, t, ar), w)));
        let ah = tu.heat * k;
        for g in &self.grids.heat {
            painter.add(grid_mesh(g, tex, size, |p, w, _| (motion::heat_offset(p, t, ah), w)));
        }
    }

    // ------------------------------------------------------------------ overlays

    fn paint_taillights(&self, painter: &Painter, pl: Placement, t: f32, k: f32) {
        let idle = self.tuning.taillight_idle * k;
        if idle <= 0.0 {
            return;
        }
        let (Some((img, at)), Some(tex)) = (&self.assets.taillights, self.textures.as_ref().and_then(|x| x.taillights.as_ref())) else { return };
        let v = idle * 0.22 * (0.5 + 0.5 * (t * 1.7).sin() * (t * 0.61).sin());
        let r = Rect::from_min_size(pl.to_screen(at.to_vec2()), vec2(img.width as f32, img.height as f32) * pl.scale);
        let add = Color32::from_rgba_premultiplied((255.0 * v) as u8, (255.0 * v) as u8, (255.0 * v) as u8, 0);
        let mut mesh = Mesh::with_texture(tex.id());
        mesh.add_rect_with_uv(r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), add);
        painter.add(mesh);
    }

    fn paint_shadows(&self, painter: &Painter, pl: Placement, t: f32, k: f32) {
        let alpha = 0.22 * self.tuning.shadows * k;
        if alpha <= 0.003 {
            return;
        }
        let col = Color32::from_rgb(6, 3, 15).gamma_multiply(alpha);
        for sh in &self.assets.manifest.palm_shadows {
            let pivot = vec2(sh.pivot[0], sh.pivot[1]);
            let crown = sh.sway_from.map_or(pivot, |c| vec2(c[0], c[1]));
            let s = motion::palm_sway(crown, t) * motion::gust(t);
            let skew = (5.0_f32.to_radians() * s).tan();
            let tx = 4.8 * s; // 3 hero px
            let xf = |p: Vec2| pl.to_screen(vec2(p.x + (p.y - pivot.y) * skew + tx, p.y));
            let mut mesh = Mesh::default();
            for leaf in &sh.leaves {
                let c = vec2(leaf.center[0], leaf.center[1]);
                let (rx, ry) = (leaf.radius[0], leaf.radius[1]);
                let (sa, ca) = leaf.angle_deg.to_radians().sin_cos();
                let feather = 4.0; // ~ the web's 2.5 px blur, in art px
                add_soft_ellipse(&mut mesh, 20, col, |u, v, grow| {
                    let (x, y) = ((rx + grow * feather) * u, (ry + grow * feather) * v);
                    xf(c + vec2(x * ca - y * sa, x * sa + y * ca))
                });
            }
            painter.add(mesh);
        }
    }

    fn paint_glint(&self, painter: &Painter, pl: Placement, t: f32, k: f32) {
        let Some(g) = &self.assets.manifest.glint else { return };
        let o = motion::glint_opacity(t) * self.tuning.glint * k;
        if o <= 0.003 {
            return;
        }
        // additive (premultiplied colour with zero alpha) ~ the web's screen blend
        let v = 0.55 * o;
        let col = Color32::from_rgba_premultiplied((255.0 * v) as u8, (236.0 * v) as u8, (190.0 * v) as u8, 0);
        let c = vec2(g.center[0], g.center[1]);
        let mut mesh = Mesh::default();
        radial(&mut mesh, 28, &[(0.0, col), (0.5, col.gamma_multiply(0.5)), (1.0, Color32::TRANSPARENT)], |u, v| {
            pl.to_screen(c + vec2(u * g.radius[0], v * g.radius[1]))
        });
        painter.add(mesh);
    }

    fn paint_smoke(&self, painter: &Painter, pl: Placement, t: f32, k: f32) {
        let o = self.tuning.smoke * k;
        if o <= 0.003 {
            return;
        }
        let mut mesh = Mesh::default();
        for (i, e) in self.assets.manifest.exhaust.iter().enumerate() {
            let base = vec2(e[0], e[1]);
            for j in 0..4 {
                let delay = i as f32 * 0.95 + j as f32 * 1.95;
                let Some(p) = motion::puff(t, delay, (i * 7 + j) as u32) else { continue };
                let a = 0.2 * p.opacity * o;
                if a <= 0.002 {
                    continue;
                }
                let col = Color32::from_rgba_unmultiplied(232, 218, 240, (a * 255.0) as u8);
                let c = base + p.offset;
                // a soft wisp, stretched along its drift and leaning with it
                let dir = p.offset.normalized();
                let (along, across) = if dir.is_finite() { (dir, dir.rot90()) } else { (vec2(0.0, -1.0), vec2(1.0, 0.0)) };
                radial(&mut mesh, 24, &[(0.0, col), (0.45, col.gamma_multiply(0.6)), (0.75, col.gamma_multiply(0.22)), (1.0, Color32::TRANSPARENT)], |u, v| {
                    pl.to_screen(c + (along * (v * 1.25) + across * (u * 0.8)) * p.radius)
                });
            }
        }
        painter.add(mesh);
    }

    fn paint_birds(&self, painter: &Painter, pl: Placement, t: f32, amp: f32) {
        let Some(tex) = &self.textures else { return };
        for (i, (spec, handle)) in self.assets.manifest.birds.iter().zip(&tex.birds).enumerate() {
            let home = vec2(spec.pos[0], spec.pos[1]);
            let size = vec2(spec.size[0], spec.size[1]);
            let offset_secs = -7.0 * i as f32;
            let draw = |at: Vec2, flap: f32, alpha: f32| {
                if alpha <= 0.003 {
                    return;
                }
                let c = at + size * 0.5;
                let half = vec2(size.x * 0.5, size.y * 0.5 * flap);
                let r = Rect::from_min_max(pl.to_screen(c - half), pl.to_screen(c + half));
                let mut mesh = Mesh::with_texture(handle.id());
                mesh.add_rect_with_uv(r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE.gamma_multiply(alpha));
                painter.add(mesh);
            };
            if self.tuning.birds && amp > 0.0 {
                let (off, op) = motion::bird_path(t, offset_secs);
                draw(home + off, motion::bird_flap(t, offset_secs), op * amp);
                draw(home, 1.0, 1.0 - amp);
            } else {
                draw(home, 1.0, 1.0);
            }
        }
    }

    fn paint_scrims(&self, painter: &Painter, rect: Rect, pl: Placement) {
        let s = &self.scrims;
        let k = pl.ref_scale;
        // soft left edge where the art starts inside the rect
        let art_left = pl.origin.x;
        if art_left > rect.left() + 0.5 {
            let bg = s.background;
            h_gradient(painter, Rect::from_x_y_ranges(art_left - 1.0..=art_left + 40.0 * k, rect.y_range()), &[(0.0, bg), (1.0, Color32::TRANSPARENT)]);
        }
        if s.left {
            let c = |a: f32| Color32::from_rgba_unmultiplied(12, 8, 34, (a * 255.0) as u8);
            let r = Rect::from_x_y_ranges(rect.left()..=rect.left() + 480.0 * k, rect.y_range());
            h_gradient(painter, r, &[(0.0, c(0.55)), (330.0 / 480.0, c(0.2)), (1.0, c(0.0))]);
        }
        if s.bottom > 0.0 {
            let h = s.bottom * k;
            let r = Rect::from_x_y_ranges(rect.x_range(), rect.bottom() - h..=rect.bottom());
            let mut mesh = Mesh::default();
            let top = Color32::TRANSPARENT;
            mesh.colored_vertex(r.left_top(), top);
            mesh.colored_vertex(r.right_top(), top);
            mesh.colored_vertex(r.left_bottom(), s.bottom_color);
            mesh.colored_vertex(r.right_bottom(), s.bottom_color);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(2, 1, 3);
            painter.add(mesh);
        }
    }
}

#[cfg(feature = "wgpu")]
fn log_warn(e: &str) {
    eprintln!("lumegx_hero: GPU path unavailable, using CPU warps: {e}");
}

// ---------------------------------------------------------------------- mesh helpers

fn make_grid(r: Rect, sx: f32, sy: f32, pl: Placement, masks: [Option<&Mask>; 2]) -> Grid {
    let cols = ((r.width() / sx).ceil() as usize).max(1) + 1;
    let rows = ((r.height() / sy).ceil() as usize).max(1) + 1;
    let mut g = Grid { cols, rows, ..Default::default() };
    for j in 0..rows {
        let y = r.top() + r.height() * j as f32 / (rows - 1) as f32;
        for i in 0..cols {
            let x = r.left() + r.width() * i as f32 / (cols - 1) as f32;
            let s = pos2(x, y);
            let p = pl.to_art(s);
            g.pos.push(s);
            g.art.push(p);
            g.w0.push(masks[0].map_or(0.0, |m| m.sample(p)));
            g.w1.push(masks[1].map_or(0.0, |m| m.sample(p)));
        }
    }
    g
}

/// Build a textured mesh over `g`, sampling the art at `p - offset` with vertex alpha.
fn grid_mesh(g: &Grid, tex: egui::TextureId, size: Vec2, f: impl Fn(Vec2, f32, f32) -> (Vec2, f32)) -> Shape {
    if g.pos.is_empty() {
        return Shape::Noop;
    }
    let mut mesh = Mesh::with_texture(tex);
    mesh.vertices.reserve(g.pos.len());
    let mut any = false;
    for idx in 0..g.pos.len() {
        let p = g.art[idx];
        let (d, a) = f(p, g.w0[idx], g.w1[idx]);
        any |= a > 0.002;
        let uv = (p - d) / size;
        mesh.vertices.push(Vertex { pos: g.pos[idx], uv: pos2(uv.x.clamp(0.0, 1.0), uv.y.clamp(0.0, 1.0)), color: Color32::from_white_alpha((a.clamp(0.0, 1.0) * 255.0) as u8) });
    }
    if !any {
        return Shape::Noop;
    }
    mesh.indices.reserve((g.cols - 1) * (g.rows - 1) * 6);
    for j in 0..g.rows - 1 {
        for i in 0..g.cols - 1 {
            let a = (j * g.cols + i) as u32;
            let b = a + 1;
            let c = a + g.cols as u32;
            let d = c + 1;
            mesh.indices.extend_from_slice(&[a, b, c, c, b, d]);
        }
    }
    Shape::mesh(mesh)
}

/// A filled ellipse with a feathered rim. `at(u, v, grow)` maps the unit circle (u, v)
/// to screen, with `grow` 0 for the solid edge and 1 for the transparent outer edge.
fn add_soft_ellipse(mesh: &mut Mesh, n: u32, col: Color32, at: impl Fn(f32, f32, f32) -> Pos2) {
    let base = mesh.vertices.len() as u32;
    mesh.colored_vertex(at(0.0, 0.0, 0.0), col);
    for i in 0..n {
        let a = std::f32::consts::TAU * i as f32 / n as f32;
        let (s, c) = a.sin_cos();
        mesh.colored_vertex(at(c, s, -0.5), col);
        mesh.colored_vertex(at(c, s, 1.0), Color32::TRANSPARENT);
    }
    for i in 0..n {
        let i0 = base + 1 + 2 * i;
        let i1 = base + 1 + 2 * ((i + 1) % n);
        mesh.add_triangle(base, i0, i1);
        mesh.add_triangle(i0, i0 + 1, i1);
        mesh.add_triangle(i1, i0 + 1, i1 + 1);
    }
}

/// A radial gradient: `stops` are (radius 0..1, colour); `at(u, v)` maps the unit circle to screen.
fn radial(mesh: &mut Mesh, n: u32, stops: &[(f32, Color32)], at: impl Fn(f32, f32) -> Pos2) {
    let base = mesh.vertices.len() as u32;
    mesh.colored_vertex(at(0.0, 0.0), stops[0].1);
    let rings = &stops[1..];
    for &(r, col) in rings {
        for i in 0..n {
            let a = std::f32::consts::TAU * i as f32 / n as f32;
            let (s, c) = a.sin_cos();
            mesh.colored_vertex(at(c * r, s * r), col);
        }
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(base, base + 1 + i, base + 1 + j);
    }
    for ring in 0..rings.len().saturating_sub(1) as u32 {
        let r0 = base + 1 + ring * n;
        let r1 = r0 + n;
        for i in 0..n {
            let j = (i + 1) % n;
            mesh.add_triangle(r0 + i, r1 + i, r0 + j);
            mesh.add_triangle(r0 + j, r1 + i, r1 + j);
        }
    }
}

/// Horizontal multi-stop gradient over `r`.
pub(crate) fn h_gradient(painter: &Painter, r: Rect, stops: &[(f32, Color32)]) {
    let mut mesh = Mesh::default();
    for (i, &(x, col)) in stops.iter().enumerate() {
        let px = r.left() + r.width() * x;
        mesh.colored_vertex(pos2(px, r.top()), col);
        mesh.colored_vertex(pos2(px, r.bottom()), col);
        if i > 0 {
            let b = (i as u32 - 1) * 2;
            mesh.add_triangle(b, b + 1, b + 2);
            mesh.add_triangle(b + 2, b + 1, b + 3);
        }
    }
    painter.add(mesh);
}
