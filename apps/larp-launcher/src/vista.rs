// LumeGX Vista — UI only. Keep the beta's play, tools and settings implementations.
use egui::{Pos2, ViewportCommand as VC};
const CORAL: Color32 = Color32::from_rgb(255, 111, 89);
const PINK: Color32 = Color32::from_rgb(252, 38, 103);
const GOLD: Color32 = Color32::from_rgb(255, 178, 98);
fn area(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
fn face(name: &str, size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(name.into()))
}
fn white(alpha: u8) -> Color32 {
    Color32::from_white_alpha(alpha)
}
fn shade(alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(14, 11, 24, alpha)
}
fn linear(p: &egui::Painter, r: Rect, a: Color32, b: Color32, down: bool) {
    let mut m = egui::Mesh::default();
    for (pt, col) in [
        (r.left_top(), a),
        (r.right_top(), if down { a } else { b }),
        (r.right_bottom(), b),
        (r.left_bottom(), if down { b } else { a }),
    ] {
        m.colored_vertex(pt, col);
    }
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    p.add(m);
}
/// A clickable area: a button, tab, card or control. It keeps the arrow, as Windows apps do;
/// their hover look says they can be clicked. Only links to web pages show the hand.
fn hit(ui: &egui::Ui, r: Rect, id: impl std::hash::Hash + std::fmt::Debug) -> egui::Response {
    let res = ui.interact(r, ui.scope_id().with(id), Sense::click());
    note_glow(ui, &res);
    res
}

/// 0 -> 1 while the pointer rests on `res`, over a fifth of a second: hover colours fade in
/// and out instead of switching.
fn ease_hover(res: &egui::Response) -> f32 {
    res.ctx.animate_bool_with_time(res.id.with("fade"), res.hovered(), 0.2)
}

/// A clickable area's hover light, painted at the end of the frame over what the area drew.
#[derive(Clone)]
struct Glow {
    layer: egui::LayerId,
    clip: Rect,
    rect: Rect,
    from: Pos2,
    t: f32,
}

const GLOWS: &str = "vista_glows";

/// Notes `res`'s hover light while it fades in or out. It starts where the pointer came in.
fn note_glow(ui: &egui::Ui, res: &egui::Response) {
    let ctx = &res.ctx;
    let key = res.id.with("glow");
    let t = ctx.animate_bool_with_time(key, res.hovered(), 0.35);
    if t <= 0. {
        ctx.data_mut(|d| d.remove::<Pos2>(key));
        return;
    }
    let pointer = ctx.pointer_hover_pos().unwrap_or(res.rect.center());
    let from = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || pointer));
    let glow = Glow { layer: res.layer_id, clip: ui.clip_rect(), rect: res.rect, from, t };
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<Glow>>(egui::Id::unique(GLOWS)).push(glow));
}

/// Paints the frame's hover lights: a soft warm light that spreads from where the pointer came
/// in across a card or button, and a soft halo behind a word or an icon with no box.
fn paint_glows(ctx: &egui::Context) {
    let glows = ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<Glow>>(egui::Id::unique(GLOWS))));
    for g in glows {
        let small = g.rect.height() < 40.;
        let ease = 1. - (1. - g.t).powi(3);
        let (clip, center, radius, alpha) = if small {
            let reach = (g.rect.width().max(g.rect.height()) * 0.62).max(22.);
            (g.rect.expand(12.), g.rect.center(), reach * (0.55 + 0.45 * ease), 30.)
        } else {
            let far = [g.rect.left_top(), g.rect.right_top(), g.rect.left_bottom(), g.rect.right_bottom()]
                .into_iter()
                .map(|q| q.distance(g.from))
                .fold(0., f32::max);
            (g.rect.shrink(2.), g.from, far * (0.2 + 0.95 * ease), 26.)
        };
        let painter = ctx.layer_painter(g.layer).with_clip_rect(clip.intersect(g.clip));
        let warm = |a: f32| Color32::from_rgba_unmultiplied(255, 118, 146, (a * g.t).round() as u8);
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(center, warm(alpha));
        let n = 40;
        for (ring, share, a) in [(0, 0.45, alpha * 0.55), (1, 1.0, 0.)] {
            let _ = ring;
            for i in 0..n {
                let angle = i as f32 / n as f32 * std::f32::consts::TAU;
                mesh.colored_vertex(center + vec2(angle.cos(), angle.sin()) * radius * share, warm(a));
            }
        }
        for i in 0..n as u32 {
            let j = (i + 1) % n as u32;
            mesh.add_triangle(0, 1 + i, 1 + j);
            mesh.add_triangle(1 + i, 1 + n as u32 + i, 1 + n as u32 + j);
            mesh.add_triangle(1 + i, 1 + n as u32 + j, 1 + j);
        }
        painter.add(mesh);
    }
}
fn txt(p: &egui::Painter, pt: Pos2, s: &str, f: FontId, col: Color32) -> Rect {
    if is_icon_font(&f) && draw_icon(p, pt + vec2(f.size / 2., 0.), s, f.size, col) {
        return Rect::from_min_size(pt - vec2(0., f.size / 2.), vec2(f.size, f.size));
    }
    p.text(pt, Align2::LEFT_CENTER, s, f, col)
}
fn center(p: &egui::Painter, pt: Pos2, s: &str, f: FontId, col: Color32) {
    if is_icon_font(&f) && draw_icon(p, pt, s, f.size, col) {
        return;
    }
    p.text(pt, Align2::CENTER_CENTER, s, f, col);
}
fn gradient_btn(p: &egui::Painter, r: Rect, a: Color32, b: Color32) {
    let center = r.shrink2(vec2(9., 0.));
    p.rect_filled(area(r.left(), r.top(), 18., r.height()), 9., a);
    p.rect_filled(area(r.right() - 18., r.top(), 18., r.height()), 9., b);
    linear(p, center, a, b, false);
}
/// A language's flag, small, drawn (no picture files).
fn flag(p: &egui::Painter, r: Rect, lang: Lang) {
    let p = p.with_clip_rect(r.intersect(p.clip_rect()));
    let rgb = Color32::from_rgb;
    match lang {
        Lang::En => {
            let (red, blue) = (rgb(191, 38, 56), rgb(44, 49, 110));
            p.rect_filled(r, 0., c::WHITE);
            let h = r.height() / 7.;
            for i in [0, 2, 4, 6] {
                p.rect_filled(area(r.left(), r.top() + h * i as f32, r.width(), h), 0., red);
            }
            let canton = area(r.left(), r.top(), r.width() * 0.44, h * 4.);
            p.rect_filled(canton, 0., blue);
            for (x, y) in [(0.25, 0.28), (0.75, 0.28), (0.5, 0.52), (0.25, 0.76), (0.75, 0.76)] {
                let at = pos2(canton.left() + canton.width() * x, canton.top() + canton.height() * y);
                p.circle_filled(at, 0.7, c::WHITE);
            }
        }
        Lang::Pt => {
            p.rect_filled(r, 0., rgb(0, 148, 64));
            let (m, x, y) = (r.center(), r.width() * 0.41, r.height() * 0.38);
            p.add(egui::Shape::convex_polygon(
                vec![pos2(m.x - x, m.y), pos2(m.x, m.y - y), pos2(m.x + x, m.y), pos2(m.x, m.y + y)],
                rgb(255, 203, 0),
                Stroke::NONE,
            ));
            p.circle_filled(m, r.height() * 0.24, rgb(48, 38, 129));
        }
        Lang::Es => {
            p.rect_filled(r, 0., rgb(198, 11, 30));
            p.rect_filled(area(r.left(), r.top() + r.height() * 0.25, r.width(), r.height() * 0.5), 0., rgb(255, 196, 0));
        }
        Lang::Fr => bands(&p, r, false, [rgb(0, 38, 153), c::WHITE, rgb(225, 0, 15)]),
        Lang::Ru => bands(&p, r, true, [c::WHITE, rgb(0, 57, 166), rgb(213, 43, 30)]),
        Lang::De => bands(&p, r, true, [rgb(20, 20, 20), rgb(221, 0, 0), rgb(255, 206, 0)]),
        Lang::Pl => {
            p.rect_filled(r, 0., c::WHITE);
            p.rect_filled(area(r.left(), r.center().y, r.width(), r.height() / 2.), 0., rgb(220, 20, 60));
        }
        Lang::Tr => {
            let red = rgb(227, 10, 23);
            p.rect_filled(r, 0., red);
            let m = pos2(r.left() + r.width() * 0.38, r.center().y);
            p.circle_filled(m, r.height() * 0.3, c::WHITE);
            p.circle_filled(m + vec2(r.height() * 0.09, 0.), r.height() * 0.24, red);
            p.circle_filled(m + vec2(r.height() * 0.42, 0.), r.height() * 0.09, c::WHITE);
        }
        Lang::ZhCn => {
            let gold = rgb(255, 222, 0);
            p.rect_filled(r, 0., rgb(222, 41, 16));
            let m = pos2(r.left() + r.width() * 0.22, r.top() + r.height() * 0.32);
            p.circle_filled(m, r.height() * 0.17, gold);
            for (x, y) in [(0.40, 0.12), (0.48, 0.26), (0.48, 0.44), (0.40, 0.58)] {
                p.circle_filled(pos2(r.left() + r.width() * x, r.top() + r.height() * y), 0.8, gold);
            }
        }
        Lang::ZhTw => {
            p.rect_filled(r, 0., rgb(254, 0, 0));
            let canton = area(r.left(), r.top(), r.width() / 2., r.height() / 2.);
            p.rect_filled(canton, 0., rgb(0, 0, 149));
            p.circle_filled(canton.center(), canton.height() * 0.3, c::WHITE);
        }
    }
    p.rect_stroke(r, 1.5, Stroke::new(1., Color32::from_black_alpha(90)), StrokeKind::Inside);
}
/// The music's level from the slider (0..100 %), up to `music_cap` (a hidden setting, in
/// percent of full; 35 by default, so the slider's 60 % default is about a fifth of full and the
/// music never starts loud).
fn music_gain(s: &Settings) -> f32 {
    let level = s.get("music_volume").parse::<f32>().unwrap_or(60.).clamp(0., 100.);
    let cap = s.get("music_cap").parse::<f32>().unwrap_or(35.).clamp(0., 100.);
    cap / 100. * level / 100.
}
/// The intro sound's level: 0.18 of full at the slider's top and never more, less as the slider
/// goes down, none with the music off.
fn intro_gain(s: &Settings) -> f32 {
    let level = s.get("music_volume").parse::<f32>().unwrap_or(60.).clamp(0., 100.);
    if s.on("music") { 0.18 * level / 100. } else { 0. }
}
/// A heart, `size` across, centred on `at`: two round lobes and a point below.
fn heart(p: &egui::Painter, at: Pos2, size: f32, color: Color32) {
    let r = size * 0.27;
    let left = at + vec2(-size * 0.22, -size * 0.12);
    let right = at + vec2(size * 0.22, -size * 0.12);
    p.circle_filled(left, r, color);
    p.circle_filled(right, r, color);
    p.add(egui::Shape::convex_polygon(
        vec![left + vec2(-r * 0.97, r * 0.25), right + vec2(r * 0.97, r * 0.25), at + vec2(0., size * 0.5)],
        color,
        Stroke::NONE,
    ));
}
/// Three equal bands: side by side, or (`stacked`) one over another.
fn bands(p: &egui::Painter, r: Rect, stacked: bool, colors: [Color32; 3]) {
    for (i, color) in colors.into_iter().enumerate() {
        let i = i as f32;
        let band = if stacked {
            area(r.left(), r.top() + r.height() * i / 3., r.width(), r.height() / 3. + 0.5)
        } else {
            area(r.left() + r.width() * i / 3., r.top(), r.width() / 3. + 0.5, r.height())
        };
        p.rect_filled(band, 0., color);
    }
}
impl App {
    fn tr(&self, es: &'static str, pt: &'static str, en: &'static str) -> &'static str {
        match self.lang {
            Lang::Es => es,
            Lang::Pt => pt,
            Lang::En => en,
            later => crate::texts::inline(later, en),
        }
    }
    /// Scales everything in the window to `z` (1 or 1.25), and the window with it, as far as
    /// the screen allows. A maximized window keeps its size.
    /// Starts a change of everything in the window to scale `z` (1 or 1.25), and of the window
    /// with it, as far as the screen allows; `step_zoom` plays it over a quarter second. A
    /// maximized window keeps its size.
    fn set_zoom(&mut self, ctx: &egui::Context, z: f32) {
        // A change still playing ends where it was going before the next one starts.
        let old = self.zoom_anim.take().map_or(ctx.zoom_factor(), |(_, to, sizes, _)| {
            if let Some((_, end)) = sizes {
                ctx.send_viewport_cmd(VC::InnerSize(end / ctx.zoom_factor()));
            }
            ctx.set_zoom_factor(to);
            to
        });
        if (z - old).abs() < 0.01 {
            return;
        }
        let (inner, monitor, maxed) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.monitor_size, v.maximized.unwrap_or(false))
        });
        // Sizes are kept in the window's own pixels (egui's points at this scale, times it).
        let sizes = inner.filter(|_| !maxed).map(|inner| {
            let now = inner.size() * old;
            if old < 1.01 {
                self.zoom_base = Some(now);
            }
            let mut to = match (z < 1.01, self.zoom_base) {
                (true, Some(base)) => base,
                _ => now * (z / old),
            };
            if let Some(screen) = monitor {
                to = to.min(screen * old * 0.94);
            }
            (now, to)
        });
        self.zoom_anim = Some((old, z, sizes, ctx.input(|i| i.time)));
        ctx.request_repaint();
    }
    /// One frame of a change of scale: the scale inside and the window's size move together,
    /// so what is on screen grows (or shrinks) evenly rather than jumping.
    fn step_zoom(&mut self, ctx: &egui::Context) {
        // A quick fade through the page's own dark colour: it covers the window, the scale and
        // the size change at once underneath (Windows shows a resized window's new edge before
        // the page is drawn at its new size), and the page fades back in at the new scale.
        const OUT: f64 = 0.09; // fading to cover
        const MOST: f64 = 0.35; // longest wait for the window to reach its new size
        const BACK: f64 = 0.18; // fading back in
        let Some((_, to, sizes, start)) = self.zoom_anim else { return };
        let now = ctx.input(|i| i.time);
        let elapsed = now - start;
        let shown = ctx.zoom_factor();
        let key = egui::Id::unique("vista_zoom_back_at");
        let cover = if elapsed < OUT {
            ctx.data_mut(|d| d.remove::<f64>(key));
            (elapsed / OUT) as f32
        } else {
            if (shown - to).abs() > 0.001 {
                if let Some((_, end)) = sizes {
                    ctx.send_viewport_cmd(VC::InnerSize(vec2(end.x.round(), end.y.round()) / shown));
                }
                ctx.set_zoom_factor(to);
            }
            // The way back in starts once the window has its new size, or after MOST at most.
            let back_at = ctx.data(|d| d.get_temp::<f64>(key)).or_else(|| {
                let settled = sizes.is_none_or(|(_, end)| {
                    ctx.input(|i| i.viewport().inner_rect.is_some_and(|r| (r.width() * shown - end.x).abs() < 3.))
                });
                (settled || elapsed > OUT + MOST).then(|| {
                    ctx.data_mut(|d| d.insert_temp(key, now + 0.03));
                    now + 0.03
                })
            });
            match back_at {
                None => 1.,
                Some(at) => {
                    let b = ((now - at) / BACK).clamp(0., 1.) as f32;
                    if b >= 1. {
                        self.zoom_anim = None;
                        ctx.data_mut(|d| d.remove::<f64>(key));
                    }
                    1. - b * b * (3. - 2. * b)
                }
            }
        };
        if cover > 0. {
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::unique("vista_zoom_cover"))
                .order(egui::Order::Tooltip)
                .fixed_pos(screen.min)
                .interactable(false)
                .show(ctx, |ui| {
                    ui.painter().rect_filled(screen.expand(4.), 0., c::PAGE.gamma_multiply(cover));
                });
        }
        ctx.request_repaint();
    }
    /// Chinese needs a font of its own: added the first time Chinese text is to be shown.
    fn want_chinese(&mut self, ctx: &egui::Context) {
        if !self.cjk {
            self.cjk = true;
            chinese_font(ctx, self.lang == Lang::ZhTw);
        }
    }
    fn topbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let r = ui.max_rect();
        // A painter of its own: the logo below takes the `ui` for itself.
        let p = &ui.painter().clone();
        let cy = r.center().y;
        let l = r.left();
        let w = r.width();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let drag = ui.interact(r, ui.scope_id().with("drag"), Sense::click_and_drag());
        if drag.drag_started() && !ctx.input(|i| i.pointer.press_origin().is_some_and(|o| o.y < 5.))
        {
            ctx.send_viewport_cmd(VC::StartDrag);
        }
        if drag.double_clicked() {
            ctx.send_viewport_cmd(VC::Maximized(!maximized));
        }
        // The logo rests as LGX and opens to LumeGX while the pointer is on it.
        let brand = hit(ui, area(l + 13., cy - 21., 170., 42.), "brand");
        if brand.clicked() {
            self.page = 6;
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(area(l + 20., cy - 16., 168., 32.)), |ui| {
            lumegx_hero::LgxLogo::new("nav")
                .style(lumegx_hero::LogoStyle::EclipseToSun)
                .font_size(if w < 990. { 19. } else { 21. })
                .icon_size(32.)
                .gap(7.)
                .trigger(lumegx_hero::Trigger::Manual(true))
                .glow(1. + 0.6 * ease_hover(&brand))
                .show(ui);
        });
        if self.lang.chinese() {
            self.want_chinese(ctx);
        }
        let right = r.right() - 117.;
        // The language's name where the bar has room for it, its two letters where not.
        let named = p.layout_no_wrap(self.lang.name().into(), strong(), c::TEXT).size().x + 56.;
        let lang_width = if w >= 1040. && (named <= 125. || w >= 1110.) { named } else { 82. };
        let lang = area(right - lang_width, cy - 16., lang_width - 7., 32.);
        let res = hit(ui, lang, "language").on_hover_text(self.t("lang_tip"));
        if res.hovered() {
            p.rect_filled(lang, 6., c::FIELD);
        }
        flag(p, area(lang.left() + 4., cy - 6.5, 19., 13.), self.lang);
        let label = if lang_width > 82. {
            self.lang.name()
        } else {
            match self.lang {
                Lang::En => "EN",
                Lang::Pt => "BR",
                Lang::Es => "ES",
                Lang::Fr => "FR",
                Lang::Pl => "PL",
                Lang::Ru => "RU",
                Lang::De => "DE",
                Lang::Tr => "TR",
                Lang::ZhCn => "简",
                Lang::ZhTw => "繁",
            }
        };
        txt(p, pos2(lang.left() + 29., cy), label, strong(), c::TEXT);
        center(
            p,
            pos2(lang.right() - 11., cy),
            "\u{e70d}",
            icon(7.),
            c::SUB,
        );
        egui::Popup::menu(&res).width(180.).show(|ui| {
            ui.set_min_width(170.);
            // The list names the Chinese languages in Chinese.
            self.want_chinese(ctx);
            for lang in Lang::ALL {
                // Room on the left for the language's flag, painted over the row.
                let row = ui.selectable_label(lang == self.lang, RichText::new(format!("          {}", lang.name())).font(body()));
                flag(ui.painter(), area(row.rect.left() + 7., row.rect.center().y - 6.5, 19., 13.), lang);
                if row.clicked() {
                    self.lang = lang;
                    if let Err(e) = std::fs::write(self.root.dir.join("LumeVista.lang"), lang.code()) {
                        self.say(e.to_string(), Kind::Warning);
                    }
                    ui.close();
                    ctx.request_repaint();
                }
            }
        });
        // The window's scale, 100 % or 125 %: everything in it with it, text, icons and
        // pictures, and the window as much bigger. Its corners open outwards at 125 %.
        // The saved scale is put back as the window is made (main.rs); its 100 % size is known.
        if !self.zoom_ready {
            self.zoom_ready = true;
            if ctx.zoom_factor() > 1.05 {
                self.zoom_base = Some(vec2(1160., 736.));
            }
        }
        self.step_zoom(ctx);
        let big_now = self.zoom_anim.map_or(ctx.zoom_factor(), |(_, to, _, _)| to) > 1.05;
        let zoom_btn = area(lang.left() - 40., cy - 16., 34., 32.);
        let zr = hit(ui, zoom_btn, "zoom").on_hover_text(if big_now { "125 %" } else { "100 %" });
        let zf = ease_hover(&zr);
        if zf > 0. {
            p.rect_filled(zoom_btn, 6., c::FIELD.gamma_multiply(zf));
        }
        let grow = ctx.animate_bool_with_time(egui::Id::unique("vista_zoom_icon"), big_now, 0.25);
        let m = zoom_btn.center();
        let line = c::SUB.lerp_to_gamma(c::WHITE, grow.max(zf * 0.7));
        p.rect_stroke(Rect::from_center_size(m, vec2(8., 8.)), 1.5, Stroke::new(1.3, line), StrokeKind::Middle);
        let off = 6.5 + 2.5 * grow;
        for (sx, sy) in [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)] {
            let corner = m + vec2(sx * off, sy * off);
            p.line_segment([corner, corner - vec2(sx * 3.2, 0.)], Stroke::new(1.5, line));
            p.line_segment([corner, corner - vec2(0., sy * 3.2)], Stroke::new(1.5, line));
        }
        if zr.clicked() {
            let z = if big_now { 1.0 } else { 1.25 };
            self.set_zoom(ctx, z);
            let _ = std::fs::write(self.root.dir.join("LumeVista.zoom"), if big_now { "100" } else { "125" });
        }
        let labels = [
            self.tr("Inicio", "Início", "Home"),
            self.t("tab_game"),
            self.t("tab_display"),
            self.t("tab_quality"),
            self.t("tab_controls"),
            self.t("tab_advanced"),
            self.t("tab_tools"),
            self.tr("Comunidad", "Comunidade", "Community"),
            self.tr("Logros", "Conquistas", "Achievements"),
        ];
        let size = if w < 970. {
            11.6
        } else if w < 1110. {
            13.
        } else {
            14.
        };
        let font = face("semibold", size);
        let widths = labels.map(|name| {
            p.layout_no_wrap(name.into(), font.clone(), c::WHITE)
                .size()
                .x
        });
        let mut x = l + if w < 990. { 174. } else { 185. };
        let interval = ((zoom_btn.left() - x - 14. - widths.iter().sum::<f32>()) / 8.).clamp(4., 27.);
        for (i, name) in labels.iter().enumerate() {
            let page = [6, 0, 1, 2, 3, 4, 5, 7, TROPHIES][i];
            let active = page == self.page;
            let rect = area(
                x - interval * 0.4,
                r.top() + 3.,
                widths[i] + interval * 0.8,
                r.height() - 6.,
            );
            let mut hint = format!("Ctrl+{i}");
            if let Some(kind) = self.highlights.tab(page) {
                kind.dot(p, pos2(x + widths[i] - 2., cy - 14.));
                hint.push_str(self.tr("  ·  Hay novedades", "  ·  Há novidades", "  ·  What's new"));
            }
            let nav = hit(ui, rect, ("nav", i)).on_hover_text(hint);
            if nav.clicked() {
                self.page = page;
            }
            txt(
                p,
                pos2(x, cy),
                name,
                font.clone(),
                if active { c::WHITE } else { c::SUB.lerp_to_gamma(c::WHITE, ease_hover(&nav)) },
            );
            if active {
                linear(
                    p,
                    area(x - 1., r.bottom() - 3., widths[i] + 2., 3.),
                    PINK,
                    CORAL,
                    false,
                );
            }
            x += widths[i] + interval;
        }
        p.vline(right + 1., cy - 10.0..=cy + 10., Stroke::new(1., c::LINE));
        for (i, (glyph, action)) in [
            ("\u{e921}", VC::Minimized(true)),
            (
                if maximized { "\u{e923}" } else { "\u{e922}" },
                VC::Maximized(!maximized),
            ),
            ("\u{e8bb}", VC::Close),
        ]
        .into_iter()
        .enumerate()
        {
            let cell = area(right + 5. + 35. * i as f32, cy - 16., 33., 32.);
            let h = hit(ui, cell, ("window", i));
            let f = ease_hover(&h);
            if f > 0. {
                p.rect_filled(cell, 6., (if i == 2 { c::ACCENT } else { c::FIELD }).gamma_multiply(f));
            }
            center(p, cell.center(), glyph, icon(8.), c::TEXT);
            if h.clicked() {
                ctx.send_viewport_cmd(action);
            }
        }
    }
    fn play_cta(&mut self, ui: &egui::Ui, r: Rect) {
        let p = ui.painter();
        let enabled = self.root.layer.is_some() && self.task.is_none() && self.share_rx.is_none();
        let response = hit(ui, r, "play").on_hover_text(self.t("play_tip"));
        let hovered = response.hovered() && enabled;
        let f = if enabled { ease_hover(&response) } else { 0. };
        let (a, b) = if !enabled {
            (c::OFF, c::OFF)
        } else if response.is_pointer_button_down_on() {
            (c::ACCENT_DOWN, c::ACCENT)
        } else {
            (
                PINK.lerp_to_gamma(c::ACCENT_HOVER, f),
                Color32::from_rgb(255, 103, 54).lerp_to_gamma(Color32::from_rgb(255, 148, 74), f),
            )
        };
        if enabled {
            for j in 1..=5 {
                p.rect_filled(
                    r.expand(j as f32 * 2.),
                    9. + j as f32 * 2.,
                    Color32::from_rgba_unmultiplied(255, 46, 87, if hovered { 10 } else { 5 }),
                );
            }
        }
        gradient_btn(p, r, a, b);
        let title = self.t("play").to_uppercase();
        let f = face("cond", 20.);
        let x = r.center().x
            - (p.layout_no_wrap(title.clone(), f.clone(), c::WHITE)
                .size()
                .x
                + 28.)
                / 2.;
        let y = r.center().y;
        p.add(egui::Shape::convex_polygon(
            vec![pos2(x, y - 8.), pos2(x + 13., y), pos2(x, y + 8.)],
            c::WHITE,
            Stroke::NONE,
        ));
        txt(p, pos2(x + 26., y - 1.), &title, f, c::WHITE);
        if enabled && response.clicked() {
            self.play(ui.ctx(), 0);
        }
    }
    fn bottom(&mut self, ui: &mut egui::Ui) {
        let r = ui.max_rect();
        let p = ui.painter();
        let cy = r.center().y;
        p.hline(r.x_range(), r.top(), Stroke::new(1., c::LINE));
        let gpu = self
            .hw
            .as_ref()
            .map(|h| format!("{}   ·   {:.0} GB", h.gpu, h.vram_gb))
            .unwrap_or_else(|| self.t("reco_wait").into());
        center(p, pos2(r.left() + 34., cy), "\u{e950}", icon(12.), c::SUB);
        let g = txt(p, pos2(r.left() + 52., cy), &gpu, strong(), c::SUB);
        let label = self.t("hide_on_play");
        let text = p.text(
            pos2(r.right() - 30., cy),
            Align2::RIGHT_CENTER,
            label,
            body(),
            c::SUB,
        );
        let sw = area(text.left() - 47., cy - 9., 36., 18.);
        let hide = hit(
            ui,
            Rect::from_min_max(sw.left_top(), text.right_bottom()).expand(4.),
            "hide_on_play",
        );
        let mut on = self.s.on("hide_on_play");
        if hide.clicked() {
            on = !on;
            self.s.set("hide_on_play", if on { "on" } else { "off" });
        }
        p.rect_filled(sw, 9., if on { c::ACCENT } else { c::OFF });
        p.circle_filled(
            pos2(if on { sw.right() - 9. } else { sw.left() + 9. }, cy),
            6.,
            c::WHITE,
        );
        // The music's level: a small slider, to the left; remembered (launcher.ini).
        let track = area(sw.left() - 26. - 72., cy - 2., 72., 4.);
        let grab = ui.interact(track.expand2(vec2(8., 9.)), ui.scope_id().with("music_volume"), Sense::click_and_drag());
        let mut level = self.s.get("music_volume").parse::<f32>().unwrap_or(60.).clamp(0., 100.);
        if (grab.dragged() || grab.clicked()) && let Some(at) = grab.interact_pointer_pos() {
            level = (((at.x - track.left()) / track.width()) * 100.).clamp(0., 100.).round();
            self.s.set("music_volume", &format!("{level:.0}"));
            let gain = music_gain(&self.s);
            let playing = self.s.on("music") && !self.game_was_running;
            if let Some(audio) = self.audio.as_mut() {
                audio.set_music_volume(gain, playing);
                audio.set_intro_volume(intro_gain(&self.s));
            }
        }
        let grab = grab.on_hover_text(format!("{level:.0} %"));
        let lit = if self.s.on("music") { c::ACCENT } else { c::OFF };
        let f = ease_hover(&grab);
        p.rect_filled(track, 2., c::OFF.gamma_multiply(0.7));
        let fill = area(track.left(), track.top(), track.width() * level / 100., track.height());
        p.rect_filled(fill, 2., lit);
        p.circle_filled(pos2(fill.right(), track.center().y), 5. + 1.5 * f, c::WHITE);
        // Music, on or off: the same switch, to the left.
        let music_text = p.text(pos2(track.left() - 14., cy), Align2::RIGHT_CENTER, self.t("music_toggle"), body(), c::SUB);
        let msw = area(music_text.left() - 47., cy - 9., 36., 18.);
        let music = hit(ui, Rect::from_min_max(msw.left_top(), music_text.right_bottom()).expand(4.), "music_switch");
        let mut playing = self.s.on("music");
        if music.clicked() {
            playing = !playing;
            self.s.set("music", if playing { "on" } else { "off" });
            if let Some(audio) = self.audio.as_mut() {
                audio.set_music(playing);
                audio.set_intro_volume(intro_gain(&self.s));
            }
        }
        p.rect_filled(msw, 9., if playing { c::ACCENT } else { c::OFF });
        p.circle_filled(pos2(if playing { msw.right() - 9. } else { msw.left() + 9. }, cy), 6., c::WHITE);
        let sw = msw;
        let vista_update = self.hub.vista.candidate(false).filter(|r| r.newer(update::VISTA));
        let (info, col) = match (&self.check, vista_update) {
            (Check::New(rel), _) => (fmt(self.t("upd_banner"), &[&rel.version_text()]), CORAL),
            (_, Some(rel)) => (format!("Vista  ·  {}",fmt(self.t("upd_banner"), &[&rel.version_text()])), CORAL),
            _ => (format!("LumeGX  v{}", self.root.version), c::SUB),
        };
        let tw = p.layout_no_wrap(info.clone(), strong(), col).size().x;
        if sw.left() - g.right() > tw + 52. {
            p.vline(
                g.right() + 17.,
                cy - 8.0..=cy + 8.,
                Stroke::new(1., c::FIELD_LINE),
            );
            let t = txt(p, pos2(g.right() + 34., cy), &info, strong(), col);
            if hit(ui, t.expand(6.), "ver")
                .on_hover_text(self.t("t_update"))
                .clicked()
            {
                self.page = 5; self.hub.jump=true;
            }
        }
    }
    /// One card of Home's quick settings: its frame, name and value; what a press opens is the
    /// caller's.
    fn quick_card(ui: &egui::Ui, r: Rect, key: &str, (label, glyph, tone): (&str, &str, Color32), shown: &str) -> egui::Response {
        let p = ui.painter();
        let h = hit(ui, r, ("quick", key));
        let on = h.hovered() || egui::Popup::menu(&h).is_open();
        p.rect_filled(r, 10., if on { c::FIELD } else { c::CARD });
        p.rect_stroke(
            r,
            10.,
            Stroke::new(1., if on { tone } else { c::CARD_LINE }),
            StrokeKind::Inside,
        );
        let pad = if r.width() > 227. { 19. } else { 12. };
        let left = r.left() + pad;
        txt(p, pos2(left, r.center().y - 14.), glyph, icon(11.), tone);
        // Shrunk to the card, which is narrow in a small window.
        let room = |from: f32, y: f32, h: f32, end: f32| area(from, y - h / 2., r.right() - end - from, h);
        fit(p, room(left + 23., r.center().y - 14., 20., 6.), Align2::LEFT_CENTER, &label.to_uppercase(), face("head", 11.5), c::SUB);
        fit(p, room(left, r.center().y + 12., 28., pad + 10.), Align2::LEFT_CENTER, shown, face("head", 18.), c::WHITE);
        center(
            p,
            pos2(r.right() - pad - 1., r.center().y + 11.),
            "\u{e70d}",
            icon(8.5),
            c::SUB,
        );
        h
    }
    fn quick(&mut self, ui: &egui::Ui, r: Rect, key: &str, look: (&str, &str, Color32)) {
        let value = self.label_of(key, self.s.get(key));
        let h = Self::quick_card(ui, r, key, look, value.split(" (").next().unwrap_or(&value));
        let pop = egui::Popup::menu(&h).width(r.width().max(230.));
        // The choices (with their filesystem checks for which upscalers are
        // there) are made only while the popup is open, not every frame
        // Home is shown.
        pop.show(|ui| {
            let cached = self.choices(key);
            let (choices, labels) = &*cached;
            ui.set_min_width((r.width() - 16.).max(216.));
            for (v, name) in choices.iter().zip(labels.iter()) {
                if ui
                    .selectable_label(self.s.get(key) == v, RichText::new(name).font(body()))
                    .clicked()
                {
                    self.set_choice(key, v);
                    ui.close();
                    ui.ctx().request_repaint();
                }
            }
        });
    }
    /// The profile's card: the one in use, all of them to pick, and the suggestion for this PC.
    fn quick_profile(&mut self, ui: &egui::Ui, r: Rect, tone: Color32) {
        let now = profiles::detect(&self.s, &self.profile_host());
        let shown = now.map_or("prof_custom", |id| profiles::profile(id).name);
        let h = Self::quick_card(ui, r, "profile", (self.t("profiles"), "\u{e945}", tone), self.t(shown));
        egui::Popup::menu(&h).width(r.width().max(230.)).show(|ui| {
            ui.set_min_width((r.width() - 16.).max(216.));
            for p in profiles::PROFILES {
                let row = ui.selectable_label(now == Some(p.id), RichText::new(self.t(p.name)).font(body()));
                if row.on_hover_text(self.t(p.tip)).clicked() {
                    self.set_profile(p.id);
                    ui.close();
                    ui.ctx().request_repaint();
                }
            }
            ui.separator();
            let reco = egui::Button::selectable(false, RichText::new(self.t("reco")).font(body()));
            if ui.add_enabled(self.hw.is_some(), reco).clicked() {
                self.recommend(false);
                ui.close();
            }
        });
    }
    fn home(&mut self, ui: &egui::Ui) {
        if !self.hero_tried {
            self.hero_tried = true;
            // Its own scrims off: the page draws its own below, over either picture.
            self.hero = lumegx_hero::HeroScene::coast().ok().map(|mut scene| {
                scene.scrims = lumegx_hero::Scrims { background: shade(255), ..lumegx_hero::Scrims::NONE };
                // The car idles a little more visibly: thicker exhaust wisps and more heat shimmer.
                scene.tuning.smoke = 1.5;
                scene.tuning.heat = 3.2;
                scene
            });
        }
        let r = ui.max_rect();
        let w = r.width();
        let inset = (w * 0.045).clamp(34., 92.);
        let quick_h = (r.height() * 0.247).clamp(130., 178.);
        let hero = area(r.left(), r.top(), w, r.height() - quick_h);
        let h = hero.height();
        let l = hero.left() + inset;
        let p = ui.painter().with_clip_rect(hero);
        // Alive only while this window is the one in use and no game of ours runs: an idle or
        // background launcher draws nothing.
        let live = ui.input(|i| i.focused) && self.game_rx.is_none();
        // Its art is built in, so it is there; were it not, the page's own colour shows.
        if let Some(scene) = self.hero.as_mut() {
            scene.set_motion(live, ui.ctx());
            scene.paint(ui, hero);
        }
        p.rect_filled(area(r.left(), r.top(), w * 0.16, h), 0., shade(255));
        linear(
            &p,
            area(r.left() + w * 0.16, r.top(), w * 0.38, h),
            shade(255),
            shade(0),
            false,
        );
        linear(
            &p,
            area(r.left(), hero.bottom() - h * 0.27, w, h * 0.27),
            shade(0),
            c::PAGE,
            true,
        );
        let scale = (h / 460.).clamp(0.68, 1.35).min(w / 1060.);
        let y = hero.center().y - 155. * scale;
        let ok = self.ok();
        // The game can start, but not with the upscaler chosen: said here, not only in Quality.
        let without = if ok { play::missing_upscaler(&self.s, self.root.layer.as_ref()) } else { None };
        let says = match without {
            Some(name) => fmt(self.t("ready_without"), &[name]),
            None => self.t(if ok { "ready" } else { "missing" }).to_owned(),
        };
        let col = if ok && without.is_none() { c::GOOD } else { GOLD };
        p.circle_filled(pos2(l + 5., y), 8., col.gamma_multiply(0.14));
        p.circle_filled(pos2(l + 5., y), 4., col);
        let status = txt(
            &p,
            pos2(l + 19., y),
            &says.to_uppercase(),
            face("head", 12.5),
            c::TEXT,
        );
        if hit(ui, status.expand(5.), "status")
            .on_hover_text(self.t("grp_status"))
            .clicked()
        {
            self.page = 0;
        }
        // The launcher's own name, never the game's: "LUME" in white, "GX" in the sunset's colours.
        let f = face("poster", 134. * scale);
        let mid = y + 106. * scale;
        let lume = txt(&p, pos2(l - 3., mid), "LUME", f.clone(), c::WHITE);
        let gx = pos2(lume.right() + 2. * scale, mid);
        let gradient =
            |k: f32| Color32::from_rgb(255, (145. - 112. * k) as u8, (68. + 49. * k) as u8);
        let (tall, wide) = (160. * scale, 260. * scale);
        for i in 0..28 {
            let k = i as f32 / 28.;
            let stripe = area(gx.x - 5., mid + (k - 0.5) * tall, wide, tall / 28. + 0.2);
            txt(&p.with_clip_rect(stripe), gx, "GX", f.clone(), gradient(k));
        }
        let sub = self.tr("EDICIÓN RDNA 1", "EDIÇÃO RDNA 1", "RDNA 1 EDITION");
        let subtitle = format!(
            "{}    /    {}",
            sub,
            self.root.version.replace("-beta.", "  BETA ")
        );
        txt(
            &p,
            pos2(l + 1., y + 209. * scale),
            &subtitle,
            face("head", 13.),
            Color32::from_rgb(218, 201, 224),
        );
        let b = area(
            l,
            y + 257. * scale,
            220. * scale.max(0.85),
            54. * scale.max(0.85),
        );
        self.play_cta(ui, b);
        let folder = area(b.right() + 15., b.top(), b.height(), b.height());
        let access = hit(ui, folder, "folder").on_hover_text(self.tr(
            "Abrir carpeta del port",
            "Abrir pasta do port",
            "Open port folder",
        ));
        p.rect_filled(folder, 10., white(if access.hovered() { 46 } else { 21 }));
        p.rect_stroke(folder, 10., Stroke::new(1., white(54)), StrokeKind::Inside);
        center(&p, folder.center(), "\u{e8b7}", icon(15.), c::WHITE);
        if access.clicked() {
            paths::open(&self.root.dir.display().to_string());
        }
        // Under PLAY: the game's own startup video, skipped or not. The footer's kind of switch.
        let sw = area(l + 1., b.bottom() + 19., 36., 18.);
        let mut on = self.s.on("skip_intro");
        let name = txt(&p, pos2(sw.right() + 11., sw.center().y), self.t("skip_intro"), body(), if on { c::TEXT } else { c::SUB });
        let skip = hit(ui, sw.union(name).expand(5.), "skip_intro").on_hover_text(self.t("skip_intro_note"));
        if skip.clicked() {
            on = !on;
            self.s.set("skip_intro", if on { "on" } else { "off" });
        }
        p.rect_filled(sw, 9., if on { c::ACCENT } else { c::OFF });
        p.circle_filled(pos2(if on { sw.right() - 9. } else { sw.left() + 9. }, sw.center().y), 6., c::WHITE);
        let p = ui.painter();
        let top = hero.bottom() + 14.;
        let heading = self.tr("AJUSTES RÁPIDOS", "AJUSTES RÁPIDOS", "QUICK SETTINGS");
        p.rect_filled(area(l, top - 7., 3., 15.), 1., PINK);
        txt(p, pos2(l + 13., top), heading, face("head", 13.5), c::WHITE);
        let all = self.tr("Todos los ajustes", "Todos os ajustes", "All settings");
        let lab = p.text(
            pos2(r.right() - inset - 21., top),
            Align2::RIGHT_CENTER,
            all,
            face("semibold", 13.),
            c::SUB,
        );
        center(
            p,
            pos2(r.right() - inset - 6., top + 1.),
            "\u{e72a}",
            icon(10.),
            CORAL,
        );
        if hit(ui, lab.expand2(vec2(22., 7.)), "all").clicked() {
            self.page = 0;
        }
        // How the game looks, how fast it runs, then the three changed most.
        let cw = (w - 2. * inset - 56.) / 5.;
        let items = [
            (
                "console",
                self.t("console"),
                "\u{e7fc}",
                Color32::from_rgb(255, 87, 134),
            ),
            (
                "resolution",
                self.t("resolution"),
                "\u{e7f4}",
                Color32::from_rgb(255, 156, 93),
            ),
            (
                "upscaler",
                self.tr("Reescalado", "Upscaling", "Upscaling"),
                "\u{e740}",
                Color32::from_rgb(183, 141, 255),
            ),
            (
                "frame_rate",
                self.tr("Límite de FPS", "Limite de FPS", "FPS limit"),
                "\u{e9d9}",
                Color32::from_rgb(94, 206, 246),
            ),
        ];
        let card = |i: usize| area(l + i as f32 * (cw + 14.), top + 26., cw, quick_h - 62.);
        self.quick_profile(ui, card(1), Color32::from_rgb(255, 122, 110));
        for (i, (k, name, gl, col)) in items.into_iter().enumerate() {
            self.quick(ui, card(if i == 0 { 0 } else { i + 1 }), k, (name, gl, col));
        }
    }
    /// The opening, over the whole window: dark, the LGX eclipse rises in, opens to LumeGX as
    /// its sun comes out, then the dark lifts off the window. Any click or key ends it at once.
    /// True while it is still on screen.
    fn intro(&mut self, ctx: &egui::Context) -> bool {
        // Timed to the intro's sound: the sun opens at 0.85 s, and song 1's first beat lands as
        // the launcher fades in, 2.34 to 2.87 s.
        const IN: f32 = 0.55; // the logo's entrance
        const OPEN: f32 = 0.85; // LGX -> LumeGX, eclipse -> sun (0.8 s of its own)
        const LIFT: f32 = 2.34; // the dark starts to lift
        const END: f32 = 2.87;
        if self.intro_done {
            return false;
        }
        let now = ctx.input(|i| i.time);
        if self.intro.is_none() {
            // The sound starts with the intro's first frame; the songs are scheduled behind it.
            // Quiet by default: the slider's 60 % is about a fifth of full for the songs. The intro
            // sound goes by the same switch and slider.
            let mut audio = crate::launcher_audio::LauncherAudio::start(intro_gain(&self.s), music_gain(&self.s));
            // Nor over a game that runs already (`poll` has looked by now).
            if !self.s.on("music") || self.game_was_running {
                audio.mute_music_now();
            }
            self.audio = Some(audio);
        }
        let t = (now - *self.intro.get_or_insert(now)) as f32;
        // Skipped only by Esc, Enter or Space: not by a click (one to bring the window forward,
        // or to take a screenshot of it) nor by other keys (Win+Shift+S).
        // The key is the opening's alone: a question that waits behind it does not see it.
        let skip = ctx.input_mut(|i| {
            let before = i.events.len();
            i.events.retain(|e| {
                !matches!(e, egui::Event::Key { key: egui::Key::Escape | egui::Key::Enter | egui::Key::Space, pressed: true, .. })
            });
            i.events.len() < before
        });
        if t >= END || skip {
            self.intro_done = true;
            return false;
        }
        let smooth = |x: f32| {
            let x = x.clamp(0., 1.);
            x * x * (3. - 2. * x)
        };
        let enter = smooth(t / IN);
        let stay = 1. - smooth((t - LIFT) / (END - LIFT));
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("vista_intro"))
            .order(egui::Order::Tooltip)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(r, 0., c::PAGE.gamma_multiply(stay));
                let size = (screen.width() * 0.07).clamp(40., 84.);
                let band = egui::Rect::from_center_size(
                    screen.center() + egui::vec2(0., (1. - enter) * 16.),
                    egui::vec2(screen.width(), size * 1.6),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(band)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                    |ui| {
                        ui.set_opacity(enter * stay);
                        // The light peaks just after the sun comes out, then settles as the
                        // dark lifts.
                        let flare = if t < 1.65 { smooth((t - 1.05) / 0.6) } else { 1. - smooth((t - 1.65) / 0.85) };
                        lumegx_hero::LgxLogo::new("intro")
                            .flare(flare)
                            .style(lumegx_hero::LogoStyle::EclipseToSun)
                            .font_size(size)
                            .fixed_width(false)
                            .trigger(lumegx_hero::Trigger::Manual(t >= OPEN))
                            .show(ui);
                    },
                );
            });
        ctx.request_repaint();
        true
    }
    /// The suggestion's strip: what it is for, the changes on one line, "Apply", and a cross.
    fn reco_strip(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some((pc, brief, _)) = self.reco_offer.clone() else { return };
        let r = ui.max_rect();
        let p = ui.painter().clone();
        let cy = r.center().y;
        center(&p, pos2(r.left() + 28., cy), "\u{ea80}", icon(16.), CORAL);
        let close = area(r.right() - 34., cy - 13., 26., 26.);
        let apply = area(close.left() - 84., cy - 14., 78., 28.);
        let words = p.with_clip_rect(area(r.left() + 52., r.top(), apply.left() - r.left() - 62., r.height()));
        words.text(
            pos2(r.left() + 54., cy - 10.),
            Align2::LEFT_CENTER,
            fmt(self.t("reco_strip"), &[&pc]),
            face("semibold", 13.5),
            c::WHITE,
        );
        words.text(pos2(r.left() + 54., cy + 10.), Align2::LEFT_CENTER, brief, body(), c::SUB);
        let yes = hit(ui, apply, "reco_apply");
        let shut = hit(ui, close, "reco_close");
        p.rect_filled(apply, 7., if yes.hovered() { c::FIELD_HOVER } else { c::FIELD });
        p.rect_stroke(apply, 7., Stroke::new(1., c::FIELD_LINE), StrokeKind::Inside);
        center(&p, apply.center(), self.t("b_apply"), face("semibold", 12.5), c::WHITE);
        center(&p, close.center(), "\u{e8bb}", icon(10.), if shut.hovered() { c::WHITE } else { c::SUB });
        if yes.clicked()
            && let Some((_, _, changes)) = self.reco_offer.take()
        {
            self.run(Then::Reco(changes), ctx);
        }
        if shut.clicked() {
            self.reco_offer = None;
        }
    }
    /// The card that asks the player about automated logs: a heart, a thank you, why the logs
    /// help and what is in them, and "Yes" or "Opt out". It comes back at each open until one
    /// is clicked, and only "Yes" sends anything. It
    /// sits in Home's picture, over the sky on the right, and covers no control.
    fn logs_card(&mut self, ui: &mut egui::Ui, width: f32) {
        let pad = 18.;
        let p = ui.painter().clone();
        let text_w = width - 2. * pad;
        let words = p.layout(self.t("logs_notice").to_owned(), body(), c::TEXT, text_w);
        let height = pad + 30. + 10. + words.size().y + 16. + 34. + pad;
        let (r, _) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        p.rect_filled(r, 14., c::CARD.gamma_multiply(0.95));
        p.rect_stroke(r, 14., Stroke::new(1., c::LINE), StrokeKind::Inside);
        // The heart, with a soft warm glow behind it.
        let at = pos2(r.left() + pad + 14., r.top() + pad + 15.);
        for (grow, alpha) in [(16., 18), (10., 34), (5., 60)] {
            p.circle_filled(at, 10. + grow, Color32::from_rgba_unmultiplied(255, 80, 120, alpha));
        }
        heart(&p, at, 13., CORAL);
        p.text(pos2(at.x + 26., at.y), Align2::LEFT_CENTER, self.t("logs_thanks"), face("semibold", 17.), c::WHITE);
        let top = r.top() + pad + 30. + 10.;
        p.galley(pos2(r.left() + pad, top), words.clone(), c::TEXT);
        let row = top + words.size().y + 16.;
        let half = (text_w - 10.) / 2.;
        let yes = area(r.left() + pad, row, half, 34.);
        let out = area(yes.right() + 10., row, half, 34.);
        let ok = hit(ui, yes, "logs_yes");
        let opt = hit(ui, out, "logs_opt_out");
        p.rect_filled(yes, 8., c::ACCENT.lerp_to_gamma(c::ACCENT_HOVER, ease_hover(&ok)));
        center(&p, yes.center(), self.t("b_yes"), face("semibold", 13.), c::WHITE);
        p.rect_filled(out, 8., c::FIELD.lerp_to_gamma(c::FIELD_HOVER, ease_hover(&opt)));
        p.rect_stroke(out, 8., Stroke::new(1., c::FIELD_LINE), StrokeKind::Inside);
        center(&p, out.center(), self.t("b_opt_out"), face("semibold", 13.), c::WHITE);
        if ok.clicked() {
            self.answer_logs(true);
        }
        if opt.clicked() {
            self.answer_logs(false);
        }
    }
    fn shell(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.highlights.visit(&self.root.dir, self.page);
        let outer = ui.max_rect();
        let w = outer.width();
        if !ctx.input(|i| i.viewport().maximized.unwrap_or(false))
            && let Some(pt) = ctx.pointer_hover_pos()
        {
            use egui::{CursorIcon as Cur, ResizeDirection as Dir};
            let dx = if pt.x < outer.left() + 5. {
                -1
            } else if pt.x > outer.right() - 5. {
                1
            } else {
                0
            };
            let dy = if pt.y < outer.top() + 5. {
                -1
            } else if pt.y > outer.bottom() - 5. {
                1
            } else {
                0
            };
            if let Some((dir, cur)) = match (dx, dy) {
                (-1, -1) => Some((Dir::NorthWest, Cur::ResizeNwSe)),
                (1, 1) => Some((Dir::SouthEast, Cur::ResizeNwSe)),
                (1, -1) => Some((Dir::NorthEast, Cur::ResizeNeSw)),
                (-1, 1) => Some((Dir::SouthWest, Cur::ResizeNeSw)),
                (0, -1) => Some((Dir::North, Cur::ResizeVertical)),
                (0, 1) => Some((Dir::South, Cur::ResizeVertical)),
                (-1, 0) => Some((Dir::West, Cur::ResizeHorizontal)),
                (1, 0) => Some((Dir::East, Cur::ResizeHorizontal)),
                _ => None,
            } {
                ctx.set_cursor_icon(cur);
                if ctx.input(|i| i.pointer.primary_pressed()) {
                    ctx.send_viewport_cmd(VC::BeginResize(dir));
                }
            }
        }
        egui::Panel::top("vista_header")
            .show_separator_line(false)
            .exact_size(64.)
            .frame(egui::Frame::new().fill(c::BASE))
            .show(ui, |ui| self.topbar(ui, ctx));
        egui::Panel::bottom("vista_status")
            .show_separator_line(false)
            .exact_size(50.)
            .frame(egui::Frame::new().fill(c::BASE))
            .show(ui, |ui| self.bottom(ui));
        // Above the footer, on every page, until it is applied or closed: the first open's
        // suggestion. No dialog: the window stays as it is and takes every click.
        // It lies over the page's bottom edge and takes no room: nothing moves or resizes
        // when it comes or goes.
        // On Home only, as a card in the picture's top right corner: over sky, and over no
        // control.
        // The player made one of its changes by hand: the offer is worked out again, and is
        // gone when nothing is left to change.
        if let Some((_, _, changes)) = &self.reco_offer
            && changes.iter().any(|(key, want)| self.s.get(key) == want)
        {
            self.reco_offer = None;
            self.recommend(true);
        }
        if self.reco_offer.is_some() && self.page == 6 {
            let wide = (w - 36.).min(590.);
            egui::Area::new(egui::Id::unique("vista_reco_offer"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos2(outer.right() - wide - 18., outer.top() + 58. + 16.))
                .show(ctx, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(wide, 54.), Sense::click());
                    ui.painter().rect_filled(r, 10., c::CARD.gamma_multiply(0.94));
                    ui.painter().rect_stroke(r, 10., Stroke::new(1., c::LINE), StrokeKind::Inside);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| self.reco_strip(ui, ctx));
                });
        }
        // On Home, in a build that sends logs, until it is answered: a card over the sky on the
        // picture's right, below the suggestion card if that shows too. It takes no room.
        if self.notice && self.page == 6 {
            let width = (w * 0.3).clamp(280., 360.);
            let below = if self.reco_offer.is_some() { 54. + 12. } else { 0. };
            egui::Area::new(egui::Id::unique("vista_logs_notice"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos2(outer.right() - width - 24., outer.top() + 58. + 64. + below))
                .show(ctx, |ui| self.logs_card(ui, width));
        }
        if self.page == 7 {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(c::PAGE))
                .show(ui, |ui| self.news(ui));
        } else if self.page == TROPHIES {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(c::PAGE))
                .show(ui, |ui| self.trophies_page(ui));
        } else if self.page == 6 {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(c::PAGE))
                .show(ui, |ui| self.home(ui));
        } else {
            egui::Panel::left("vista_district")
                .show_separator_line(false)
                .exact_size((w * 0.345).clamp(282., 560.))
                .resizable(false)
                .frame(egui::Frame::new().fill(c::BASE))
                .show(ui, |ui| self.side(ui));
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(c::PAGE))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("settings", self.page))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame::new()
                                .inner_margin(egui::Margin::symmetric(26, 17))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    match self.page {
                                        0 => self.page_game(ui),
                                        1 => self.page_display(ui),
                                        2 => self.page_quality(ui),
                                        3 => self.page_controls(ui),
                                        4 => self.page_advanced(ui),
                                        _ => self.page_tools(ui),
                                    }
                                });
                        });
                });
        }
    }
}



#[cfg(test)]
mod sound {
    use super::*;

    #[test]
    fn the_intro_sound_goes_by_the_music_switch_and_slider_and_never_over_its_top() {
        let gain = |ini: &str| intro_gain(&Settings::parse(ini));
        for (ini, want) in [
            ("music_volume = 100\n", 0.18),
            ("music_volume = 900\n", 0.18),
            ("music_volume = 100\nmusic_cap = 100\n", 0.18),
            ("music_volume = 50\n", 0.09),
            ("music_volume = 0\n", 0.),
            ("music = off\nmusic_volume = 100\n", 0.),
        ] {
            assert!((gain(ini) - want).abs() < 1e-6, "{ini}: {}", gain(ini));
        }
    }
}
