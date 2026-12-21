//! The LumeGX logo: the LGX drawer (UME slides out from behind the L) and the
//! eclipse-to-sun reveal, with the timings of the web prototypes.

use std::sync::Arc;

use egui::epaint::{Mesh, TextShape};
use egui::{pos2, vec2, Color32, Galley, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

use crate::easing::{CubicBezier as Cb, Timing, Tween};
use crate::fonts;

/// Which logo animation to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogoStyle {
    /// Striped sun icon; UME slides out from behind the L (the front page logo).
    Drawer,
    /// Rests as LGX under an eclipse ring; as UME slides out, the ring opens into the sun.
    EclipseToSun,
}

/// Brand colours.
pub mod colors {
    use egui::Color32;
    pub const SUN_TOP: Color32 = Color32::from_rgb(0xFF, 0xCC, 0x55);
    pub const SUN_MID: Color32 = Color32::from_rgb(0xFE, 0x73, 0x64);
    pub const SUN_BOTTOM: Color32 = Color32::from_rgb(0xFB, 0x1A, 0x73);
    pub const GX_FROM: Color32 = Color32::from_rgb(0xFF, 0x2F, 0x86);
    pub const GX_FROM_ECLIPSE: Color32 = Color32::from_rgb(0xFB, 0x1A, 0x73);
    pub const GX_TO: Color32 = Color32::from_rgb(0xFF, 0x9A, 0x3D);
    pub const HORIZON: Color32 = Color32::from_rgb(0xF3, 0xEE, 0xF8);
}

/// Gaps in the sun, from vista.png (viewBox 0..100, sun r = 48 at 50,50): y and height.
const SUN_GAPS: [(f32, f32); 5] = [(44.6, 2.3), (55.1, 3.1), (65.6, 3.9), (76.0, 4.7), (86.5, 5.5)];

/// Animated values, all 0..1 progress or the CSS values themselves.
#[derive(Clone, Debug)]
struct LogoAnim {
    open: bool,
    drawer: Tween,
    ume_shift: Tween,
    ume_opacity: Tween,
    sun_opacity: Tween,
    sun_scale: Tween,
    ring_opacity: Tween,
    ring_scale: Tween,
    hz_opacity: Tween,
    glow_opacity: Tween,
    glow_scale: Tween,
    wm_bright: Tween,
    wm_glow: Tween,
    /// Scripted play: (start time); opens at +0.6 s and closes at +3.4 s.
    script: Option<f64>,
}

impl LogoAnim {
    fn new(style: LogoStyle, open: bool) -> Self {
        let o = if open { 1.0 } else { 0.0 };
        let eclipse = style == LogoStyle::EclipseToSun;
        Self {
            open,
            drawer: Tween::at(o),
            ume_shift: Tween::at(o),
            ume_opacity: Tween::at(if open { 1.0 } else { 0.4 }),
            sun_opacity: Tween::at(if open || !eclipse { 1.0 } else { 0.0 }),
            sun_scale: Tween::at(if open || !eclipse { 1.0 } else { 0.6 }),
            ring_opacity: Tween::at(if open || !eclipse { 0.0 } else { 1.0 }),
            ring_scale: Tween::at(if open { 1.41 } else { 1.0 }),
            hz_opacity: Tween::at(if open || !eclipse { 0.0 } else { 1.0 }),
            glow_opacity: Tween::at(if open { 1.0 } else { 0.12 }),
            glow_scale: Tween::at(if open { 1.0 } else { 0.55 }),
            wm_bright: Tween::at(if open || !eclipse { 1.0 } else { 0.82 }),
            wm_glow: Tween::at(o),
            script: None,
        }
    }

    fn set(&mut self, style: LogoStyle, open: bool, now: f64, motion: bool) {
        if open == self.open {
            return;
        }
        self.open = open;
        let eclipse = style == LogoStyle::EclipseToSun;
        // CSS timings from the prototypes (front page drawer: .75/.55 s, eclipse: .8/.6 s)
        let (d_open, d_close) = if eclipse { (0.8, 0.6) } else { (0.75, 0.55) };
        let t = |d: f32, delay: f32, e: Cb| if motion { Timing::new(d, delay, e) } else { Timing::new(0.0, 0.0, Cb::LINEAR) };
        if open {
            self.drawer.retarget(1.0, now, t(d_open, 0.0, Cb::DRAWER_OPEN));
            self.ume_shift.retarget(1.0, now, t(d_open, 0.0, Cb::DRAWER_OPEN));
            self.ume_opacity.retarget(1.0, now, t(0.3, 0.0, Cb::EASE_OUT));
            if eclipse {
                self.sun_opacity.retarget(1.0, now, t(0.6, 0.1, Cb::EASE_OUT));
                self.sun_scale.retarget(1.0, now, t(0.8, 0.0, Cb::DRAWER_OPEN));
                self.ring_opacity.retarget(0.0, now, t(0.6, 0.15, Cb::EASE_OUT));
                self.ring_scale.retarget(1.41, now, t(0.8, 0.0, Cb::DRAWER_OPEN));
                self.hz_opacity.retarget(0.0, now, t(0.3, 0.0, Cb::EASE_OUT));
                self.wm_bright.retarget(1.0, now, t(0.8, 0.2, Cb::EASE_OUT));
            }
            self.glow_opacity.retarget(1.0, now, t(0.8, 0.1, Cb::EASE_OUT));
            self.glow_scale.retarget(1.0, now, t(1.0, 0.0, Cb::DRAWER_OPEN));
            self.wm_glow.retarget(1.0, now, t(0.8, 0.2, Cb::EASE_OUT));
        } else {
            self.drawer.retarget(0.0, now, t(d_close, 0.0, Cb::DRAWER_CLOSE));
            self.ume_shift.retarget(0.0, now, t(d_close, 0.0, Cb::DRAWER_CLOSE));
            self.ume_opacity.retarget(0.4, now, t(0.4, 0.0, Cb::EASE_IN));
            if eclipse {
                self.sun_opacity.retarget(0.0, now, t(0.5, 0.0, Cb::EASE_IN));
                self.sun_scale.retarget(0.6, now, t(0.6, 0.0, Cb::DRAWER_CLOSE));
                self.ring_opacity.retarget(1.0, now, t(0.5, 0.1, Cb::EASE_OUT));
                self.ring_scale.retarget(1.0, now, t(0.6, 0.0, Cb::DRAWER_CLOSE));
                self.hz_opacity.retarget(1.0, now, t(0.4, 0.2, Cb::EASE_OUT));
                self.wm_bright.retarget(0.82, now, t(0.6, 0.0, Cb::EASE_IN));
            }
            self.glow_opacity.retarget(0.12, now, t(0.6, 0.0, Cb::EASE_IN));
            self.glow_scale.retarget(0.55, now, t(0.6, 0.0, Cb::EASE_IN));
            self.wm_glow.retarget(0.0, now, t(0.6, 0.0, Cb::EASE_IN));
        }
    }

    fn busy(&self, now: f64) -> bool {
        self.script.is_some()
            || [
                &self.drawer,
                &self.ume_shift,
                &self.ume_opacity,
                &self.sun_opacity,
                &self.sun_scale,
                &self.ring_opacity,
                &self.ring_scale,
                &self.hz_opacity,
                &self.glow_opacity,
                &self.glow_scale,
                &self.wm_bright,
                &self.wm_glow,
            ]
            .iter()
            .any(|t| !t.is_done(now))
    }
}

/// What opens the logo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Opens while the pointer is over it (the front page behaviour).
    Hover,
    /// You decide: `true` = LumeGX, `false` = LGX.
    Manual(bool),
}

/// The LumeGX logo widget.
///
/// ```no_run
/// # fn f(ui: &mut egui::Ui) {
/// use lumegx_hero::{LgxLogo, LogoStyle};
/// LgxLogo::new("nav_logo").style(LogoStyle::EclipseToSun).font_size(21.0).show(ui);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct LgxLogo {
    id: Id,
    style: LogoStyle,
    font_size: f32,
    icon_size: Option<f32>,
    gap: Option<f32>,
    trigger: Trigger,
    motion: bool,
    glow: f32,
    fixed_width: bool,
    flare: f32,
}

impl LgxLogo {
    pub fn new(id_salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        Self {
            id: Id::unique(("lumegx_logo", id_salt)),
            style: LogoStyle::Drawer,
            font_size: 21.0,
            icon_size: None,
            gap: None,
            trigger: Trigger::Hover,
            motion: true,
            glow: 1.0,
            fixed_width: true,
            flare: 0.0,
        }
    }

    pub fn style(mut self, style: LogoStyle) -> Self {
        self.style = style;
        self
    }

    /// Wordmark font size in points (21 in the nav bar, 104 on the logo stage).
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    /// Icon size in points. Default: 1.52 x font size (32 pt beside 21 pt text, as in the nav).
    pub fn icon_size(mut self, size: f32) -> Self {
        self.icon_size = Some(size);
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = Some(gap);
        self
    }

    pub fn trigger(mut self, trigger: Trigger) -> Self {
        self.trigger = trigger;
        self
    }

    /// `false` jumps between states with no animation (for reduced motion).
    pub fn motion(mut self, motion: bool) -> Self {
        self.motion = motion;
        self
    }

    /// Strength of the warm glow behind the sun and the wordmark (0 = none).
    pub fn glow(mut self, glow: f32) -> Self {
        self.glow = glow;
        self
    }

    /// A flare of light, 0..1 (default 0): the sun runs hotter and whiter, its glow and the
    /// letters' bloom grow. For a moment's peak, as in an intro.
    pub fn flare(mut self, flare: f32) -> Self {
        self.flare = flare.clamp(0.0, 1.0);
        self
    }

    /// Reserve the open width so nothing beside the logo moves (default true).
    pub fn fixed_width(mut self, fixed: bool) -> Self {
        self.fixed_width = fixed;
        self
    }

    /// Play the prototype's intro once: rest, open at 0.6 s, close at 3.4 s.
    pub fn play(ctx: &egui::Context, id_salt: impl std::hash::Hash + std::fmt::Debug, style: LogoStyle) {
        let id = Id::unique(("lumegx_logo", id_salt));
        let now = ctx.input(|i| i.time);
        ctx.data_mut(|d| {
            let a = d.get_temp_mut_or_insert_with(id, || LogoAnim::new(style, false));
            a.set(style, false, now, false);
            a.script = Some(now);
        });
        ctx.request_repaint();
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let ctx = ui.ctx().clone();
        let now = ui.input(|i| i.time);
        let family = fonts::family(&ctx, fonts::WORDMARK);
        let fs = self.font_size;
        let lay = |s: &str| ui.painter().layout_job(fonts::job(s, family.clone(), fs, None, Color32::WHITE, -0.01 * fs));
        let (g_l, g_ume, g_gx) = (lay("L"), lay("UME"), lay("GX"));
        let icon = self.icon_size.unwrap_or(fs * 1.52);
        let gap = self.gap.unwrap_or(fs / 3.0);
        let text_h = g_l.size().y;
        let gx_pad = 0.14 * fs; // the web's padding-right on GX (3 px at 21 px)
        let open_w = icon + gap + g_l.size().x + g_ume.size().x + g_gx.size().x + gx_pad;

        let mut anim: LogoAnim = ctx.data_mut(|d| d.get_temp(self.id)).unwrap_or_else(|| LogoAnim::new(self.style, matches!(self.trigger, Trigger::Manual(true))));
        let p_drawer = anim.drawer.value(now);
        let cur_w = icon + gap + g_l.size().x + g_ume.size().x * p_drawer + g_gx.size().x + gx_pad;
        let width = if self.fixed_width { open_w } else { cur_w };
        let (rect, response) = ui.allocate_exact_size(vec2(width, icon.max(text_h)), Sense::hover());

        // decide the target
        let want = match self.trigger {
            Trigger::Hover => response.hovered(),
            Trigger::Manual(o) => o,
        };
        let mut target = want;
        if let Some(start) = anim.script {
            let t = now - start;
            if response.hovered() || t > 3.4 {
                anim.script = None;
            } else {
                target = (0.6..3.4).contains(&t);
            }
        }
        anim.set(self.style, target, now, self.motion);
        if anim.busy(now) {
            ctx.request_repaint();
        }

        if ui.is_rect_visible(rect) {
            let painter = ui.painter().with_clip_rect(rect.expand(icon).intersect(ui.clip_rect()));
            let icon_rect = Rect::from_min_size(pos2(rect.left(), rect.center().y - icon * 0.5), Vec2::splat(icon));
            paint_icon(&painter, icon_rect, self.style, &anim, now, self.glow, self.flare);
            let text_top = rect.center().y - text_h * 0.5;
            paint_wordmark(&painter, pos2(icon_rect.right() + gap, text_top), [&g_l, &g_ume, &g_gx], self.style, &anim, now, fs, self.glow, self.flare);
        }

        ctx.data_mut(|d| d.insert_temp(self.id, anim));
        response.on_hover_text_at_pointer("LumeGX")
    }
}

// ---------------------------------------------------------------------- painting

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

fn scale_rgb(c: Color32, k: f32) -> Color32 {
    let m = |x: u8| (x as f32 * k).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_premultiplied(m(c.r()), m(c.g()), m(c.b()), c.a())
}

/// Paint the sun icon into `r` (a square). Public so you can use the mark on its own.
pub fn paint_sun(painter: &Painter, r: Rect, opacity: f32, scale: f32) {
    paint_sun_inner(painter, r, opacity, scale);
}

#[allow(clippy::too_many_arguments)]
fn paint_icon(painter: &Painter, r: Rect, style: LogoStyle, a: &LogoAnim, now: f64, glow: f32, flare: f32) {
    let glow = glow * (1.0 + 1.8 * flare);
    let u = r.width() / 100.0; // points per viewBox unit
    let c = r.center();
    let at = |x: f32, y: f32| pos2(r.left() + x * u, r.top() + y * u);

    // glow (radial, behind)
    let go = a.glow_opacity.value(now) * glow;
    if go > 0.003 && style == LogoStyle::EclipseToSun {
        let gs = a.glow_scale.value(now);
        let rad = 171.0 * u * gs;
        let c0 = Color32::from_rgba_unmultiplied(255, 122, 69, (0.5 * go * 255.0) as u8);
        let c1 = Color32::from_rgba_unmultiplied(255, 47, 134, (0.18 * go * 255.0) as u8);
        let mut mesh = Mesh::default();
        let stops = [(0.0, c0), (0.4, c1), (0.7, Color32::TRANSPARENT)];
        let n = 40;
        mesh.colored_vertex(c, stops[0].1);
        for &(rr, col) in &stops[1..] {
            for i in 0..n {
                let ang = std::f32::consts::TAU * i as f32 / n as f32;
                mesh.colored_vertex(c + vec2(ang.cos(), ang.sin()) * rad * rr, col);
            }
        }
        for i in 0..n {
            let j = (i + 1) % n;
            mesh.add_triangle(0, 1 + i, 1 + j);
            mesh.add_triangle(1 + i, 1 + n + i, 1 + j);
            mesh.add_triangle(1 + j, 1 + n + i, 1 + n + j);
        }
        painter.add(mesh);
    }

    // sun, and at a flare a white-gold core of light behind it
    let so = a.sun_opacity.value(now);
    if so > 0.003 && flare > 0.003 {
        let rad = 78.0 * u;
        let core = Color32::from_rgba_unmultiplied(255, 236, 200, (0.75 * flare * so * 255.0) as u8);
        let mut mesh = Mesh::default();
        mesh.colored_vertex(c, core);
        let n = 40;
        for i in 0..n {
            let ang = std::f32::consts::TAU * i as f32 / n as f32;
            mesh.colored_vertex(c + vec2(ang.cos(), ang.sin()) * rad, Color32::TRANSPARENT);
        }
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        painter.add(mesh);
    }
    if so > 0.003 {
        paint_sun_heat(painter, r, so, a.sun_scale.value(now), flare);
    }

    if style != LogoStyle::EclipseToSun {
        return;
    }
    // eclipse ring: r 34, stroke 6, diagonal gradient, dimmed below the horizon (y > 62)
    let ro = a.ring_opacity.value(now);
    if ro > 0.003 {
        let rs = a.ring_scale.value(now);
        let n = 120;
        let (r_in, r_out) = ((34.0 - 3.0) * rs, (34.0 + 3.0) * rs);
        let mut mesh = Mesh::default();
        for i in 0..=n {
            let ang = std::f32::consts::TAU * i as f32 / n as f32;
            let (s, co) = ang.sin_cos();
            for rr in [r_in, r_out] {
                let (x, y) = (50.0 + co * rr, 50.0 + s * rr);
                // gradient along the diagonal of the ring's box
                let lo = 50.0 - 37.0 * rs;
                let span = 74.0 * rs;
                let tt = (((x - lo) / span) + ((y - lo) / span)) * 0.5;
                let col = if tt < 0.5 { lerp_color(colors::SUN_TOP, colors::SUN_MID, tt * 2.0) } else { lerp_color(colors::SUN_MID, colors::SUN_BOTTOM, tt * 2.0 - 1.0) };
                let dim = if y > 62.0 { 0x4a as f32 / 255.0 } else { 1.0 };
                mesh.colored_vertex(at(x, y), col.gamma_multiply(ro * dim));
            }
        }
        for i in 0..n {
            let b = (i * 2) as u32;
            mesh.add_triangle(b, b + 1, b + 2);
            mesh.add_triangle(b + 2, b + 1, b + 3);
        }
        painter.add(mesh);
    }
    // horizon line
    let ho = a.hz_opacity.value(now);
    if ho > 0.003 {
        painter.line_segment([at(6.0, 62.0), at(94.0, 62.0)], Stroke::new(2.0 * u, colors::HORIZON.gamma_multiply(ho)));
        // round caps
        for x in [6.0, 94.0] {
            painter.circle_filled(at(x, 62.0), u, colors::HORIZON.gamma_multiply(ho));
        }
    }
}

fn paint_sun_inner(painter: &Painter, r: Rect, opacity: f32, scale: f32) {
    paint_sun_heat(painter, r, opacity, scale, 0.0);
}

/// The sun, its colours `heat` (0..1) of the way to white-hot.
fn paint_sun_heat(painter: &Painter, r: Rect, opacity: f32, scale: f32, heat: f32) {
    let u = r.width() / 100.0;
    let at = |x: f32, y: f32| pos2(r.left() + x * u, r.top() + y * u);
    let rad = 48.0 * scale;
    let (top, bot) = (50.0 - rad, 50.0 + rad);
    // slabs between the gaps (the gaps stay put while the sun scales, as in the SVG mask)
    let mut edges = vec![top];
    for (y, h) in SUN_GAPS {
        edges.push(y);
        edges.push(y + h);
    }
    edges.push(bot);
    let mut mesh = Mesh::default();
    for slab in edges.chunks(2) {
        let (y0, y1) = (slab[0].max(top), slab[1].min(bot));
        if y1 <= y0 {
            continue;
        }
        let steps = (((y1 - y0) / 1.5).ceil() as usize).max(1);
        let base = mesh.vertices.len() as u32;
        for k in 0..=steps {
            let y = y0 + (y1 - y0) * k as f32 / steps as f32;
            let dy = y - 50.0;
            let half = (rad * rad - dy * dy).max(0.0).sqrt();
            let col = lerp_color(colors::SUN_TOP, colors::SUN_BOTTOM, (y - top) / (bot - top));
            let col = lerp_color(col, Color32::from_rgb(255, 246, 228), heat * 0.55).gamma_multiply(opacity);
            mesh.colored_vertex(at(50.0 - half, y), col);
            mesh.colored_vertex(at(50.0 + half, y), col);
        }
        for k in 0..steps as u32 {
            let b = base + k * 2;
            mesh.add_triangle(b, b + 1, b + 2);
            mesh.add_triangle(b + 2, b + 1, b + 3);
        }
    }
    painter.add(mesh);
}

/// Recolour a galley's glyphs: `color_at(x)` gets the absolute x of each vertex.
fn tinted(galley: &Arc<Galley>, pos: Pos2, color_at: impl Fn(f32) -> Color32) -> Arc<Galley> {
    let mut g = galley.clone();
    let gm = Arc::make_mut(&mut g);
    for placed in &mut gm.rows {
        let row_x = pos.x + placed.pos.x;
        let row = Arc::make_mut(&mut placed.row);
        for v in &mut row.visuals.mesh.vertices {
            v.color = color_at(row_x + v.pos.x);
        }
    }
    g
}

#[allow(clippy::too_many_arguments)]
fn paint_wordmark(painter: &Painter, pos: Pos2, [g_l, g_ume, g_gx]: [&Arc<Galley>; 3], style: LogoStyle, a: &LogoAnim, now: f64, fs: f32, glow: f32, flare: f32) {
    let bright = a.wm_bright.value(now);
    let white = scale_rgb(Color32::WHITE, bright);
    let p = a.drawer.value(now);
    let x_ume = pos.x + g_l.size().x;
    let cell = g_ume.size().x * p;
    let x_gx = x_ume + cell;
    let gx_w = g_gx.size().x + 0.14 * fs;
    let (from, to) = if style == LogoStyle::EclipseToSun { (colors::GX_FROM_ECLIPSE, colors::GX_TO) } else { (colors::GX_FROM, colors::GX_TO) };
    let gx_color = |x: f32| scale_rgb(lerp_color(from, to, (x - x_gx) / gx_w), bright);

    // At a flare, light comes off the white letters (L and UME only: GX keeps its deep colours
    // and dark edge): a soft, wide glow behind them, far past the letters' own dark edge.
    if flare > 0.003 {
        let left = pos.x;
        let right = x_ume + cell;
        let centre = pos2((left + right) * 0.5, pos.y + g_l.size().y * 0.52);
        let (rx, ry) = (((right - left) * 0.5 + fs * 0.9).max(fs), fs * 1.05);
        let core = Color32::from_rgba_unmultiplied(255, 240, 226, (0.34 * flare * 255.0) as u8);
        let mid = Color32::from_rgba_unmultiplied(255, 200, 170, (0.12 * flare * 255.0) as u8);
        let n = 48;
        let mut mesh = Mesh::default();
        mesh.colored_vertex(centre, core);
        for (k, col) in [(0.55_f32, mid), (1.0, Color32::TRANSPARENT)] {
            for i in 0..n {
                let ang = std::f32::consts::TAU * i as f32 / n as f32;
                mesh.colored_vertex(centre + vec2(ang.cos() * rx * k, ang.sin() * ry * k), col);
            }
        }
        for i in 0..n as u32 {
            let j = (i + 1) % n as u32;
            mesh.add_triangle(0, 1 + i, 1 + j);
            mesh.add_triangle(1 + i, 1 + n as u32 + i, 1 + j);
            mesh.add_triangle(1 + j, 1 + n as u32 + i, 1 + n as u32 + j);
        }
        painter.add(mesh);
    }

    // warm glow around the letters once open (drop-shadow 0 0 18px rgba(255,122,69,.45))
    let wg = a.wm_glow.value(now) * glow * if style == LogoStyle::EclipseToSun { 1.0 } else { 0.0 };
    if wg > 0.01 {
        let halo = Color32::from_rgba_unmultiplied(255, 122, 69, (0.45 * wg * 255.0 / 14.0) as u8);
        let radius = 18.0 * fs / 104.0;
        let ume_clip = painter.with_clip_rect(Rect::from_x_y_ranges(x_ume..=x_ume + cell + 0.16 * fs, -f32::INFINITY..=f32::INFINITY).intersect(painter.clip_rect()));
        for ring in [0.35_f32, 0.7, 1.0] {
            for i in 0..8 {
                let ang = std::f32::consts::TAU * (i as f32 + ring) / 8.0;
                let d = vec2(ang.cos(), ang.sin()) * radius * ring;
                for (g, x, pnt) in [(g_l, pos.x, painter), (g_gx, x_gx, painter)] {
                    pnt.add(TextShape::new(pos2(x, pos.y) + d, (*g).clone(), halo).with_override_text_color(halo));
                }
                let ume_x = x_ume - g_ume.size().x * (1.0 - a.ume_shift.value(now));
                ume_clip.add(TextShape::new(pos2(ume_x, pos.y) + d, g_ume.clone(), halo).with_override_text_color(halo));
            }
        }
    }

    painter.add(Shape::galley(pos, g_l.clone(), white));
    // UME, clipped at the L (left) and with room for the italic overhang (right)
    if cell > 0.01 || a.drawer.target() > 0.0 {
        let clip = Rect::from_x_y_ranges(x_ume..=x_ume + cell + 0.16 * fs, (pos.y - fs)..=(pos.y + 2.0 * fs)).intersect(painter.clip_rect());
        let ume_x = x_ume - g_ume.size().x * (1.0 - a.ume_shift.value(now));
        let op = a.ume_opacity.value(now);
        painter.with_clip_rect(clip).add(Shape::galley(pos2(ume_x, pos.y), g_ume.clone(), white.gamma_multiply(op)).with_override_text_color_opt(white.gamma_multiply(op)));
    }
    let gx_pos = pos2(x_gx, pos.y);
    painter.add(Shape::galley(gx_pos, tinted(g_gx, gx_pos, gx_color), Color32::WHITE));
}

trait OverrideOpt {
    fn with_override_text_color_opt(self, c: Color32) -> Shape;
}

impl OverrideOpt for Shape {
    fn with_override_text_color_opt(self, c: Color32) -> Shape {
        match self {
            Shape::Text(t) => Shape::Text(t.with_override_text_color(c)),
            other => other,
        }
    }
}
