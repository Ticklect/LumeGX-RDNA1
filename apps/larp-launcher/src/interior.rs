// Illustrated interior pages. The original LumeGX settings, actions and dialogs are reused.
fn fit(
    p: &egui::Painter,
    rect: Rect,
    anchor: Align2,
    label: &str,
    mut font: FontId,
    color: Color32,
) {
    let dims = p
        .layout_no_wrap(label.to_string(), font.clone(), color)
        .size();
    if dims.x > rect.width() {
        font.size = (font.size * rect.width() / dims.x - 0.25).max(10.);
    }
    let pt = if anchor == Align2::RIGHT_CENTER {
        rect.right_center()
    } else if anchor == Align2::LEFT_CENTER {
        rect.left_center()
    } else {
        rect.center()
    };
    p.with_clip_rect(rect).text(pt, anchor, label, font, color);
}
fn slot(ui: &mut egui::Ui, h: f32) -> Rect {
    let w = ui.available_width();
    ui.allocate_exact_size(vec2(w, h), Sense::hover()).0
}
fn cell(r: Rect, i: usize, n: usize) -> Rect {
    let step = (r.width() + 12.) / n as f32;
    area(r.left() + i as f32 * step, r.top(), step - 12., r.height())
}
fn panel(p: &egui::Painter, r: Rect, tone: Color32, sel: bool, hover: bool) {
    // The hover look fades in and out (keyed by the card's place: the same card next frame).
    let key = egui::Id::unique(("panel_fade", r.min.x as i32, r.min.y as i32, r.max.x as i32, r.max.y as i32));
    let h = p.ctx().animate_bool_with_time(key, hover, 0.2);
    p.rect_filled(r, 11., c::CARD.lerp_to_gamma(c::FIELD, h));
    if sel {
        p.rect_filled(r, 11., tone.gamma_multiply(0.13));
    }
    p.rect_stroke(
        r,
        11.,
        Stroke::new(
            if sel { 1.6 } else { 1. },
            if sel {
                tone
            } else {
                c::CARD_LINE.lerp_to_gamma(tone.gamma_multiply(0.8), h)
            },
        ),
        StrokeKind::Inside,
    );
    if sel {
        let at = r.right_top() + vec2(-17., 17.);
        p.circle_filled(at, 8., tone);
        p.add(egui::Shape::line(
            vec![at + vec2(-3.8, 0.), at + vec2(-1., 2.8), at + vec2(4., -3.)],
            Stroke::new(1.7, c::BASE),
        ));
    }
}
fn monitor(p: &egui::Painter, pt: Pos2, mode: usize, tone: Color32) {
    let r = Rect::from_center_size(pt, vec2(42., 26.));
    p.rect_stroke(r, 4., Stroke::new(1.6, tone), StrokeKind::Inside);
    p.line_segment(
        [pt + vec2(0., 13.), pt + vec2(0., 17.)],
        Stroke::new(2., tone),
    );
    p.line_segment(
        [pt + vec2(-8., 17.), pt + vec2(8., 17.)],
        Stroke::new(2., tone),
    );
    let rect = if mode == 0 {
        r.shrink(4.)
    } else if mode == 1 {
        r.shrink(2.)
    } else {
        r.shrink2(vec2(9., 6.))
    };
    linear(
        p,
        rect,
        tone.gamma_multiply(0.22),
        tone.gamma_multiply(0.7),
        false,
    );
    if mode == 2 {
        p.rect_stroke(rect, 1., Stroke::new(1., tone), StrokeKind::Inside);
        p.hline(rect.x_range(), rect.top() + 3., Stroke::new(1., tone));
    }
}
impl App {
    fn color(&self) -> Color32 {
        [
            Color32::from_rgb(255, 111, 114),
            Color32::from_rgb(80, 204, 255),
            Color32::from_rgb(215, 139, 255),
            GOLD,
            Color32::from_rgb(255, 92, 172),
            Color32::from_rgb(65, 223, 195),
        ][self.page.min(5)]
    }
    fn side(&mut self, ui: &mut egui::Ui) {
        let r = ui.max_rect();
        let p = ui.painter();
        let w = r.width();
        let a = self.color();
        let texture = self.gallery.get_or_insert_with(|| {
            let im = image::load_from_memory(include_bytes!("../assets/districts.jpg"))
                .expect("districts")
                .into_rgba8();
            ui.ctx().load_texture(
                "districts",
                egui::ColorImage::from_rgba_unmultiplied(
                    [im.width() as usize, im.height() as usize],
                    im.as_raw(),
                ),
                egui::TextureOptions::LINEAR,
            )
        });
        let texture = texture.clone();
        let page = self.page;
        let title = self
            .t([
                "tab_game",
                "tab_display",
                "tab_quality",
                "tab_controls",
                "tab_advanced",
                "tab_tools",
            ][page])
            .to_uppercase();
        let pic = area(r.left(), r.top(), w, r.height() * 0.61);
        let uv = area(
            (page % 2) as f32 * 0.5 + 0.006,
            (page / 2) as f32 / 3. + 0.005,
            0.488,
            0.323,
        );
        let ratio = uv.width() / uv.height() * texture.resolution()[0] as f32
            / texture.resolution()[1] as f32;
        let size = vec2(
            uv.width().min(uv.width() * pic.aspect_ratio() / ratio),
            uv.height().min(uv.height() * ratio / pic.aspect_ratio()),
        );
        p.image(
            texture.id(),
            pic,
            Rect::from_center_size(uv.center(), size),
            c::WHITE,
        );
        linear(
            p,
            area(
                pic.left(),
                pic.top() + pic.height() * 0.22,
                w,
                pic.height() * 0.78,
            ),
            shade(8),
            c::BASE,
            true,
        );
        let left = r.left() + w * 0.085;
        let width = w * 0.83;
        let y = pic.bottom() - r.height() * 0.135;
        let eyebrow = format!("LUMEGX    /    0{}   /   06", page + 1);
        txt(p, pos2(left, y - 39.), &eyebrow, face("head", 12.), a);
        fit(
            p,
            area(left - 1., y - 27., width, 79.),
            Align2::LEFT_CENTER,
            &title,
            face("poster", 62.),
            c::WHITE,
        );
        let lines = [
            [("console", "console"), ("language", "game_language")],
            [("resolution", "resolution"), ("frame_rate", "rate")],
            [("upscaler", "upscaler"), ("texture_detail", "texture")],
            [("input", "input"), ("keyboard", "keyboard")],
            [("recording_threads", "beta_workers"), ("pipeline_wait", "wait")],
            [("console", "console"), ("resolution", "resolution")],
        ];
        let bottom = r.bottom() - 88.;
        let first = y + 62.;
        let step = (bottom - first) / 2.;
        for (i, (key, label)) in lines[page].iter().enumerate() {
            let cy = first + step * (i as f32 + 0.5);
            let name = self.t(label);
            let name = if *key == "upscaler" {
                self.tr("Reescalado", "Upscaling", "Upscaling")
            } else {
                name
            };
            let value = self.label_of(key, self.s.get(key));
            p.hline(
                left..=left + width,
                cy - step * 0.5,
                Stroke::new(1., white(24)),
            );
            // The name has what the value leaves it.
            let value = value.split(" (").next().unwrap_or(&value);
            let font = face("semibold", if w < 352. { 12.5 } else { 14. });
            let taken = p.layout_no_wrap(value.to_owned(), font.clone(), c::WHITE).size().x;
            fit(
                p,
                area(left, cy - 13., (width - taken - 12.).max(width * 0.51), 26.),
                Align2::LEFT_CENTER,
                name,
                body(),
                c::SUB,
            );
            fit(
                p,
                area(left + width * 0.52, cy - 12., width * 0.48, 24.),
                Align2::RIGHT_CENTER,
                value,
                font,
                c::WHITE,
            );
        }
        self.play_cta(ui, area(left, r.bottom() - 72., width, 48.));
    }
    fn group(&self, ui: &mut egui::Ui, name: &str) {
        let r = slot(ui, 28.);
        let p = ui.painter();
        let a = self.color();
        let t = txt(
            p,
            r.left_center(),
            &name.to_uppercase(),
            face("head", 13.),
            a,
        );
        p.hline(
            t.right() + 14.0..=r.right(),
            r.center().y,
            Stroke::new(1., c::LINE),
        );
    }
    fn pad(&self, ui: &mut egui::Ui) {
        ui.add_space(7.);
    }
    fn choose(
        &mut self,
        ui: &egui::Ui,
        r: Rect,
        key: &str,
        (label, note): (&str, &str),
        gl: &str,
        enabled: bool,
    ) {
        let tone = self.color();
        let p = ui.painter();
        let choices = self.choices(key);
        let (vs, names) = &*choices;
        let val = self.label_of(key, self.s.get(key));
        let res = if enabled {
            hit(ui, r, ("choose", key))
        } else {
            ui.interact(r, ui.scope_id().with(key), Sense::hover())
        };
        let popup = egui::Popup::menu(&res).width(r.width().max(245.));
        panel(
            p,
            r,
            tone,
            false,
            enabled && (res.hovered() || popup.is_open()),
        );
        let cy = r.center().y;
        center(
            p,
            pos2(r.left() + 26., cy),
            gl,
            icon(15.),
            if enabled { tone } else { c::DIM },
        );
        let x = r.left() + 50.;
        let w = r.width() - x + r.left() - 32.;
        fit(
            p,
            area(x, cy - 21., w + 17., 18.),
            Align2::LEFT_CENTER,
            self.t(label),
            face("semibold", 12.5),
            c::SUB,
        );
        fit(
            p,
            area(x, cy - 2., w, 24.),
            Align2::LEFT_CENTER,
            &val,
            face("head", 16.),
            if enabled { c::WHITE } else { c::DIM },
        );
        center(p, pos2(r.right() - 18., cy), "\u{e70d}", icon(8.), c::SUB);
        if !note.is_empty() {
            res.clone().on_hover_text(self.t(note));
        }
        if enabled {
            popup.show(|ui| {
                ui.set_min_width((r.width() - 16.).max(230.));
                egui::ScrollArea::vertical()
                    .max_height(275.)
                    .show(ui, |ui| {
                        for (v, n) in vs.iter().zip(names.iter()) {
                            if ui
                                .selectable_label(
                                    v == self.s.get(key),
                                    RichText::new(n).font(body()),
                                )
                                .clicked()
                            {
                                self.s.set(key, v.clone());
                                ui.close();
                                ui.ctx().request_repaint();
                            }
                        }
                    });
            });
        }
    }
    fn switch(&mut self, ui: &egui::Ui, r: Rect, key: &str, title: &str, note: &str, gl: &str) {
        let on = self.s.on(key);
        self.switch_value(ui, r, key, title, note, gl, on);
    }

    /// [`Self::switch`] showing `on`, which may differ from the choice kept: only a click changes that.
    fn switch_value(&mut self, ui: &egui::Ui, r: Rect, key: &str, title: &str, note: &str, gl: &str, mut on: bool) {
        let p = ui.painter();
        let a = self.color();
        let feature = self.highlights.find(self.page, key);
        // Keep dismissal and the toggle in separate hit targets.
        let mut main = r;
        let mut toggle_clicked = false;
        let mut toggle_hovered = false;
        if let Some(f) = feature {
            let badge = f.badge(r, self.lang);
            main.max.x = badge.left() - 5.;
            let mut right = r;
            right.min.x = badge.right() + 5.;
            let toggle = hit(ui, right, ("toggle", key)).on_hover_text(self.t(note));
            toggle_clicked = toggle.clicked();
            toggle_hovered = toggle.hovered();
        }
        let res = hit(ui, main, ("switch", key)).on_hover_text(self.t(note)).on_disabled_hover_text(self.t(note));
        if res.clicked() || toggle_clicked {
            on = !on;
            self.s.set(key, if on { "on" } else { "off" });
        }
        panel(p, r, a, false, res.hovered() || toggle_hovered);
        let cy = r.center().y;
        center(
            p,
            pos2(r.left() + 25., cy),
            gl,
            icon(15.),
            if on { a } else { c::SUB },
        );
        let title_width = if feature.is_some() { main.width() - 54. } else { r.width() - 116. };
        if p.layout_no_wrap(self.t(title).into(), face("semibold", 12.), c::WHITE)
            .size()
            .x
            > title_width
        {
            let galley = p.layout(
                self.t(title).into(),
                face("semibold", 12.5),
                c::WHITE,
                title_width,
            );
            p.galley(
                pos2(r.left() + 48., cy - galley.size().y / 2.),
                galley,
                c::WHITE,
            );
        } else {
            fit(
                p,
                area(r.left() + 48., cy - 18., title_width, 21.),
                Align2::LEFT_CENTER,
                self.t(title),
                face("semibold", 14.5),
                c::WHITE,
            );
            txt(
                p,
                pos2(r.left() + 48., cy + 11.),
                if on { self.t("on") } else { self.t("off") },
                desc(),
                if on { a } else { c::SUB },
            );
        }
        let sw = area(r.right() - 53., cy - 10., 38., 20.);
        p.rect_filled(sw, 10., if on { a } else { c::FIELD_LINE });
        p.circle_filled(
            pos2(
                if on {
                    sw.right() - 10.
                } else {
                    sw.left() + 10.
                },
                cy,
            ),
            7.,
            if on { c::BASE } else { c::WHITE },
        );
        if let Some(feature) = feature {
            self.show_feature(ui, r, feature);
        }
    }
    fn action(
        &self,
        ui: &egui::Ui,
        r: Rect,
        id: &str,
        (name, desc): (&str, &str),
        gl: &str,
        ready: bool,
    ) -> bool {
        let p = ui.painter();
        let tone = self.color();
        let hit = if ready {
            hit(ui, r, ("action", id))
        } else {
            ui.interact(r, ui.scope_id().with(id), Sense::hover())
        };
        let h = hit.hovered() && ready;
        panel(p, r, tone, false, h);
        let at = pos2(r.left() + 28., r.center().y);
        p.rect_filled(
            Rect::from_center_size(at, vec2(34., 34.)),
            9.,
            tone.gamma_multiply(0.10),
        );
        center(p, at, gl, icon(14.), if ready { tone } else { c::DIM });
        let x = r.left() + 57.;
        fit(
            p,
            area(x, at.y - 21., r.width() - 87., 24.),
            Align2::LEFT_CENTER,
            name,
            face("semibold", 15.5),
            if ready { c::WHITE } else { c::SUB },
        );
        let short = if id == "suggest"
            && let Some(h) = &self.hw
        {
            format!(
                "{}   ·   {:.0} GB   ·   {} × {}   ·   {} Hz",
                h.gpu, h.vram_gb, h.screen_w, h.screen_h, h.hz
            )
        } else {
            desc.to_string()
        };
        fit(
            p,
            area(x, at.y + 2., r.width() - 87., 20.),
            Align2::LEFT_CENTER,
            &short,
            face("semibold", 12.),
            c::SUB,
        );
        center(
            p,
            pos2(r.right() - 18., at.y),
            "\u{e76c}",
            icon(9.),
            if h { tone } else { c::SUB },
        );
        hit.on_hover_text(desc).clicked() && ready
    }
    /// What PS5 Pro is, and that its ray-traced shadows are left out where they are.
    fn ps5_tip(&self) -> String {
        let tip = self.t("prof_ps5pro_tip");
        if self.profile_host().rt { tip.to_owned() } else { format!("{tip}\n\n{}", self.t("prof_no_rt")) }
    }
    /// Draw the console illustration without changing the card's hit area or selection tint.
    fn console_art(&mut self, p: &egui::Painter, pt: Pos2, value: &str, tone: Color32) {
        let column = match value {
            "series-s" => 0.,
            "series-x" => 1.,
            profiles::PS5_PRO => 2.,
            _ => return,
        };
        // The three 64-point SVGs are exported at 2× into one transparent PNG (S, X, Pro).
        let sheet = self.console_icons.get_or_insert_with(|| {
            let im = image::load_from_memory(include_bytes!("../assets/console/picker.png"))
                .expect("embedded console illustrations")
                .into_rgba8();
            p.ctx().load_texture(
                "console picker",
                egui::ColorImage::from_rgba_unmultiplied(
                    [im.width() as usize, im.height() as usize],
                    im.as_raw(),
                ),
                egui::TextureOptions::LINEAR,
            )
        });
        p.circle_filled(pt, 35., tone.gamma_multiply(0.08));
        p.image(
            sheet.id(),
            Rect::from_center_size(pt, vec2(64., 64.)),
            Rect::from_min_max(pos2(column / 3., 0.), pos2((column + 1.) / 3., 1.)),
            Color32::WHITE,
        );
    }
    fn options(&mut self, ui: &mut egui::Ui, key: &str, items: &[(&str, &str, &str)], tip: &str) {
        let wide = key == "console";
        let r = slot(
            ui,
            if wide {
                98.
            } else if key == "frame_rate" {
                62.
            } else {
                92.
            },
        );
        let a = self.color();
        for (i, (value, label, sub)) in items.iter().enumerate() {
            let tile = cell(r, i, items.len());
            let p = ui.painter();
            let ps5 = *value == profiles::PS5_PRO;
            let res = hit(ui, tile, (key, i)).on_hover_text(if ps5 { self.ps5_tip() } else { tip.to_owned() });
            if res.clicked() {
                self.set_choice(key, value);
            }
            let on = self.s.get(key) == *value;
            let col = if on { a } else { c::SUB };
            let pt = tile.center();
            panel(p, tile, a, on, res.hovered());
            if wide {
                // Three across: in a small window the picture keeps its room and the texts shrink.
                let art = (tile.width() * 0.16).max(35.);
                self.console_art(
                    &p.with_clip_rect(tile.intersect(p.clip_rect())),
                    pos2(tile.left() + art, pt.y + 2.),
                    value,
                    col,
                );
                let x = tile.left() + (tile.width() * 0.31).max(art + 27.);
                fit(
                    p,
                    area(x, pt.y - 27., tile.right() - x - 19., 33.),
                    Align2::LEFT_CENTER,
                    label,
                    face("head", if tile.width() < 200. { 14. } else { 20. }),
                    c::WHITE,
                );
                fit(
                    p,
                    area(x, pt.y + 6., tile.right() - x - 9., 19.),
                    Align2::LEFT_CENTER,
                    sub,
                    face("semibold", 13.),
                    col,
                );
            } else if key == "frame_rate" {
                let base = pt + vec2(-47., 9.);
                for j in 0..5 {
                    let bh = (j + 1) as f32 * 4.;
                    p.rect_filled(
                        area(base.x + j as f32 * 5., base.y - bh, 3., bh),
                        1.,
                        if j <= i + 2 { col } else { c::FIELD_LINE },
                    );
                }
                txt(p, pos2(pt.x - 14., pt.y), label, face("head", 18.), c::TEXT);
            } else {
                let at = pt - vec2(0., 14.);
                if key == "window_mode" {
                    monitor(p, at, i, col);
                } else {
                    center(p, at, sub, icon(21.), col);
                }
                fit(
                    p,
                    area(tile.left() + 9., pt.y + 8., tile.width() - 18., 26.),
                    Align2::CENTER_CENTER,
                    label,
                    face("semibold", 15.),
                    c::WHITE,
                );
            }
        }
        self.pad(ui);
    }
    fn page_game(&mut self, ui: &mut egui::Ui) {
        if let Check::New(r) = &self.check {
            let tag = fmt(self.t("home_upd"), &[&r.version_text()]);
            let rect = slot(ui, 64.);
            if self.action(
                ui,
                rect,
                "upd",
                (&tag,
                self.t("home_upd_note")),
                "\u{e895}",
                self.task.is_none(),
            ) {
                self.on_update();
            }
        }
        self.group(ui, self.t("console"));
        self.options(
            ui,
            "console",
            &[
                (
                    "series-s",
                    "Xbox Series S",
                    self.tr(
                        "Menor consumo de memoria",
                        "Menor uso de memória",
                        "Lower memory use",
                    ),
                ),
                (
                    "series-x",
                    "Xbox Series X",
                    self.tr(
                        "Mayor detalle gráfico",
                        "Mais detalhes gráficos",
                        "Higher visual detail",
                    ),
                ),
                (
                    profiles::PS5_PRO,
                    "PS5 Pro",
                    self.tr("Sombras trazadas", "Sombras com ray tracing", "Ray-traced shadows"),
                ),
            ],
            self.t("console_note"),
        );
        let row = slot(ui, 70.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "language",
            ("game_language",
            "game_language_note"),
            "\u{e774}",
            true,
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "prompts",
            ("prompts",
            "prompts_note"),
            "\u{e7fc}",
            true,
        );
        let row = slot(ui, 64.);
        self.switch(ui, row, "discord", "discord", "discord_note", "\u{e8bd}");
        self.pad(ui);
        // The suggestion for this PC.
        let pair = slot(ui, 65.);
        let note = match &self.hw {
            Some(hw) => fmt(
                self.t("reco_note"),
                &[
                    &hw.gpu,
                    &format!("{:.0}", hw.vram_gb),
                    &hw.screen_w.to_string(),
                    &hw.screen_h.to_string(),
                    &hw.hz.to_string(),
                    &format!("{:.0}", hw.ram_gb),
                ],
            ),
            None => self.t("reco_wait").to_owned(),
        };
        if self.action(
            ui,
            pair,
            "suggest",
            (self.t("reco"),
            &note),
            "\u{e945}",
            self.hw.is_some(),
        ) {
            self.recommend(false);
        }
        self.pad(ui);
        self.group(ui, self.t("game_folder"));
        let mut dir = self.s.get("game_dir").to_owned();
        let row = slot(ui, 48.);
        let p = ui.painter();
        panel(p, row, self.color(), false, false);
        center(
            p,
            pos2(row.left() + 24., row.center().y),
            "\u{e8b7}",
            icon(14.),
            self.color(),
        );
        let browse_rect = area(row.right() - 117., row.top() + 6., 110., 36.);
        let res = hit(ui, browse_rect, "browse").on_hover_text(self.t("browse_desc"));
        p.rect_filled(
            browse_rect,
            7.,
            if res.hovered() {
                c::FIELD_HOVER
            } else {
                c::FIELD
            },
        );
        center(
            p,
            browse_rect.center(),
            self.t("browse"),
            face("semibold", 13.),
            c::TEXT,
        );
        let browse = res.clicked();
        ui.put(
            area(row.left() + 46., row.top() + 7., row.width() - 173., 34.),
            egui::TextEdit::singleline(&mut dir)
                .frame(egui::Frame::NONE)
                .align(Align2::LEFT_CENTER)
                .font(body())
                .desired_width(row.width() - 173.),
        );
        if browse && self.folder_rx.is_none() {
            let (tx, rx) = channel();
            let (title, start) = (self.t("browse_desc"), dir.clone());
            std::thread::spawn(move || {
                let _ = tx.send(paths::pick_folder(title, &start));
            });
            self.folder_rx = Some(rx);
        }
        if dir != self.s.get("game_dir") {
            // As typed: a `\` taken off its end could never be typed on from.
            self.s.set("game_dir", dir.replace(['\r', '\n', '\0'], ""));
        }
        self.pad(ui);
        self.group(ui, self.t("grp_status"));
        self.developer_hint(ui);
        self.status(ui);
    }
    /// A quiet line on Windows before 24H2 with Developer Mode off, and a button to Windows' own
    /// page for it (see `system::developer_mode_hint`). Takes no room elsewhere.
    fn developer_hint(&mut self, ui: &mut egui::Ui) {
        let back = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))));
        let extra = self.s.get("extra");
        if back || self.dev_hint.as_ref().is_none_or(|(_, by)| by != extra) {
            self.dev_hint = Some((system::developer_mode_hint(extra), extra.to_owned()));
        }
        if !matches!(self.dev_hint, Some((true, _))) {
            return;
        }
        let button = 84.;
        let galley = ui.painter().layout(self.t("dev_mode").to_owned(), desc(), c::BANNER_TEXT, ui.available_width() - 44. - button - 24.);
        let r = slot(ui, (galley.size().y + 22.).max(48.));
        let p = ui.painter();
        panel(p, r, self.color(), false, false);
        center(p, pos2(r.left() + 20., r.center().y), "\u{e946}", icon(12.), c::SUB);
        p.galley(pos2(r.left() + 39., r.center().y - galley.size().y / 2.), galley, c::BANNER_TEXT);
        let open = area(r.right() - button - 7., r.center().y - 17., button, 34.);
        let res = hit(ui, open, "developer_mode").on_hover_text("ms-settings:developers");
        p.rect_filled(open, 7., if res.hovered() { c::FIELD_HOVER } else { c::FIELD });
        center(p, open.center(), self.t("b_open"), face("semibold", 13.), c::TEXT);
        if res.clicked() {
            paths::open("ms-settings:developers");
        }
    }
    fn status(&mut self, ui: &mut egui::Ui) {
        let layer = self.root.layer.clone();
        let l = layer.as_ref();
        if self.cache_filled.is_none()
            && let Some(layer) = l
        {
            // The two folders a start fills; the others hold a file or two whatever was compiled.
            let cache = layer.home.join("cache");
            self.cache_filled = Some(["shaders", "pipelines"].iter().any(|d| paths::holds_files(&cache.join(d))));
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Dot {
            Good,
            /// Not here, and nothing chosen needs it: an offer, not a problem.
            Offer,
            Warn,
            Bad,
        }
        // A set that is not here: a warning only when a choice asks for it.
        let absent = |needed: bool| if needed { Dot::Warn } else { Dot::Offer };
        let upscaler = play::missing_upscaler(&self.s, l);
        let dlss_chosen = self.s.get("upscaler").starts_with("dlss ");
        let mut rows: Vec<(&str, Dot, String, String, Option<deps::Set>)> = Vec::new();
        let found = self.t("found").to_owned();
        // A set that is there: found, or, when its DLLs are not the ones fetched (see
        // `deps::swapped`), which files differ and a click to put the checked ones back.
        let there = |key: &'static str, set: deps::Set, path: String| match self.swaps.iter().find(|(s, _)| *s == set) {
            None => (key, Dot::Good, found.clone(), path, None),
            Some((_, w)) => (
                key,
                Dot::Warn,
                self.t(if w.publisher { "dll_other_version" } else { "dll_replaced" }).to_owned(),
                format!("{}\n{path}", w.files.join(", ")),
                Some(set),
            ),
        };
        match l {
            Some(layer) => rows.push((
                "st_layer",
                Dot::Good,
                found.clone(),
                layer.exe.display().to_string(),
                None,
            )),
            None => rows.push((
                "st_layer",
                Dot::Bad,
                self.t("not_found").to_owned(),
                String::new(),
                None,
            )),
        }
        if play::has_agility(l) {
            rows.push(there(
                "st_agility",
                deps::Set::Agility,
                l.map(|l| {
                    l.bin
                        .join("D3D12")
                        .join("D3D12Core.dll")
                        .display()
                        .to_string()
                })
                .unwrap_or_default(),
            ));
        } else {
            rows.push((
                "st_agility",
                Dot::Bad,
                self.t("agility_missing").to_owned(),
                String::new(),
                Some(deps::Set::Agility),
            ));
        }
        if play::has_fsr(l) {
            rows.push(there(
                "st_fsr",
                deps::Set::Fsr,
                l.map(|l| l.bin.join("fsr").display().to_string())
                    .unwrap_or_default(),
            ));
        } else {
            rows.push((
                "st_fsr",
                absent(upscaler.is_some() || self.s.get("frame_generation").starts_with("fsr ")),
                self.t("fsr_missing").to_owned(),
                String::new(),
                Some(deps::Set::Fsr),
            ));
        }
        if self.has_rtx {
            if play::has_dlss(l) {
                rows.push(there(
                    "st_dlss",
                    deps::Set::Dlss,
                    l.map(|l| l.bin.join("dlss").display().to_string())
                        .unwrap_or_default(),
                ));
            } else {
                rows.push((
                    "st_dlss",
                    absent(upscaler == Some("DLSS")),
                    self.t("dlss_missing").to_owned(),
                    String::new(),
                    Some(deps::Set::Dlss),
                ));
            }
        } else {
            // DLSS on another card: HelixSR's, built on this PC when asked.
            match play::helixsr_dll(l) {
                Some(dll) => rows.push((
                    "st_helixsr",
                    Dot::Good,
                    found.clone(),
                    dll.display().to_string(),
                    None,
                )),
                None => rows.push((
                    "st_helixsr",
                    absent(upscaler == Some("DLSS")),
                    self.t("helixsr_missing").to_owned(),
                    String::new(),
                    Some(deps::Set::Helixsr),
                )),
            }
            // HelixSR's FSR 4, beside AMD's files.
            if play::has_fsr(l) {
                match play::helix_fsr_dir(l) {
                    Some(dir) => rows.push(("st_helixfsr", Dot::Good, found.clone(), dir.display().to_string(), None)),
                    None => rows.push((
                        "st_helixfsr",
                        absent(self.s.get("fsr_version") == "helix"),
                        self.t("helixfsr_missing").to_owned(),
                        String::new(),
                        Some(deps::Set::HelixFsr),
                    )),
                }
            }
            // Its optional Preset K network, once HelixSR is there.
            if play::helixsr_dll(l).is_some() {
                match play::helixsr_k_dll(l) {
                    Some(dll) => rows.push((
                        "st_presetk",
                        Dot::Good,
                        found.clone(),
                        dll.display().to_string(),
                        None,
                    )),
                    None => rows.push((
                        "st_presetk",
                        absent(dlss_chosen && self.s.get("dlss_model") == "k"),
                        self.t("presetk_missing").to_owned(),
                        String::new(),
                        Some(deps::Set::PresetK),
                    )),
                }
            }
        }
        if play::has_xess(l) && play::has_xess_sr(l) {
            rows.push(there(
                "st_xess",
                deps::Set::Xess,
                l.map(|l| l.bin.join("xess").display().to_string())
                    .unwrap_or_default(),
            ));
        } else {
            rows.push((
                "st_xess",
                absent(upscaler == Some("XeSS")),
                self.t("xess_missing").to_owned(),
                String::new(),
                Some(deps::Set::Xess),
            ));
        }
        let dir = self.s.get("game_dir").trim().to_owned();
        let game = match self.game_state() {
            GameExe::Ok => (Dot::Good, self.t("game_ok").to_owned()),
            GameExe::Empty(n) => (
                Dot::Bad,
                fmt(self.t("game_empty"), &[&paths::format_bytes(n)]),
            ),
            GameExe::Cloud => (Dot::Bad, self.t("game_cloud").to_owned()),
            GameExe::Missing => (
                Dot::Bad,
                if dir.is_empty() {
                    self.t("game_none")
                } else {
                    self.t("game_wrong")
                }
                .to_owned(),
            ),
        };
        rows.push(("st_game", game.0, game.1, dir, None));
        match (l, self.cache_filled) {
            (Some(layer), Some(filled)) => rows.push((
                "st_cache",
                Dot::Good,
                self.t(if filled { "cache_ready" } else { "cache_empty" }).to_owned(),
                layer.home.join("cache").display().to_string(),
                None,
            )),
            _ => rows.push(("st_cache", Dot::Bad, "-".to_owned(), String::new(), None)),
        }
        let busy = self.task.is_some();
        let mut get: Option<deps::Set> = None;

        let cols = if ui.available_width() >= 645. { 3 } else { 2 };
        for pair in rows.chunks(cols) {
            let row = slot(ui, if pair.len() == 1 { 38. } else { 53. });
            for (i, (key, dot, value, tip, set)) in pair.iter().enumerate() {
                let r = cell(row, i, pair.len());
                let p = ui.painter();
                let tone = match dot {
                    Dot::Good => c::GOOD,
                    Dot::Offer => c::SUB,
                    Dot::Warn => GOLD,
                    Dot::Bad => c::BAD,
                };
                let can = set.is_some() && !busy && l.is_some();
                let res = if can {
                    hit(ui, r, key)
                } else {
                    ui.interact(r, ui.scope_id().with(key), Sense::hover())
                };
                panel(p, r, tone, false, can && res.hovered());
                let pt = pos2(r.left() + 20., r.center().y);
                p.circle_filled(pt, 9., tone.gamma_multiply(0.13));
                center(
                    p,
                    pt,
                    match dot {
                        Dot::Good => "\u{e73e}",
                        Dot::Offer => "+",
                        Dot::Warn | Dot::Bad => "!",
                    },
                    if *dot == Dot::Good {
                        icon(8.)
                    } else {
                        strong()
                    },
                    tone,
                );
                let width = r.width() - 46.;
                let last = pair.len() == 1;
                fit(
                    p,
                    area(
                        r.left() + 39.,
                        pt.y - if last { 11. } else { 21. },
                        width,
                        22.,
                    ),
                    Align2::LEFT_CENTER,
                    self.t(key),
                    face("semibold", 13.5),
                    c::TEXT,
                );
                // A set that is there but not as fetched: its state shown, a click puts it back.
                let replaced = set.is_some_and(|s| self.swaps.iter().any(|(x, _)| *x == s)) && *dot == Dot::Warn;
                let tipfull = if let Some(source) = set {
                    let url = match source {
                        deps::Set::Agility => paths::AGILITY_PAGE,
                        deps::Set::Fsr => paths::FSR_PAGE,
                        deps::Set::Dlss => paths::DLSS_PAGE,
                        deps::Set::Xess => paths::XESS_PAGE,
                        deps::Set::Helixsr | deps::Set::PresetK | deps::Set::HelixFsr => paths::HELIXSR_PAGE,
                    };
                    if can && res.clicked() {
                        get = Some(*source);
                    }
                    if replaced {
                        format!("{value}\n{tip}\n{}\n{url}", self.t("dll_swap_tip"))
                    } else {
                        format!(
                            "{value}\n{}\n{url}",
                            self.t(match source {
                                deps::Set::Helixsr => "helixsr_tip",
                                deps::Set::PresetK => "presetk_tip",
                                _ => "get_it_tip",
                            })
                        )
                    }
                } else {
                    format!("{value}\n{tip}")
                };
                let label = if replaced {
                    value.clone()
                } else if set.is_some() {
                    format!("{}  →", self.t("get_it"))
                } else if *key == "st_game" && *dot == Dot::Good {
                    found.clone()
                } else {
                    value.clone()
                };
                fit(
                    p,
                    if last {
                        area(r.left() + 33., pt.y - 10., width, 20.)
                    } else {
                        area(r.left() + 39., pt.y + 2., width, 19.)
                    },
                    if last {
                        Align2::RIGHT_CENTER
                    } else {
                        Align2::LEFT_CENTER
                    },
                    &label,
                    face("semibold", 12.),
                    tone,
                );
                res.on_hover_text(tipfull);
            }
        }
        if let Some(task) = &self.task
            && let Work::Deps(_) = task.work
        {
            let p = task.progress.lock().map(|p| p.clone()).unwrap_or_default();
            banner(ui, &format!("… {p}"), false);
        }
        if let Some(set) = get {
            if set == deps::Set::Helixsr || set == deps::Set::PresetK {
                // Someone else's program, NVIDIA's DLL under NVIDIA's license, a long build: asked first.
                let key = if set == deps::Set::PresetK { "m_presetk" } else { "m_helixsr" };
                self.ask(self.t(key), Kind::Question, Then::Deps(vec![set]));
            } else if self.swaps.iter().any(|(s, _)| *s == set) {
                // Files the player may have put there.
                let text = self.tr(
                    "Estos archivos no son los que descarga el launcher. ¿Cambiarlos por los originales?\n\nLos actuales se guardan al lado, con .before en el nombre.",
                    "Estes arquivos não são os que o launcher baixa. Trocar pelos originais?\n\nOs atuais ficam guardados ao lado, com .before no nome.",
                    "These files are not the ones the launcher fetches. Replace them with the originals?\n\nThe present ones are kept beside them, with .before in the name.",
                );
                self.ask(text, Kind::Question, Then::Deps(vec![set]));
            } else {
                self.start_task(Work::Deps(vec![set]));
            }
        }
    }

    fn page_display(&mut self, ui: &mut egui::Ui) {
        self.group(ui, self.t("window"));
        self.options(
            ui,
            "window_mode",
            &[
                ("borderless", self.t("v_borderless"), ""),
                ("fullscreen", self.t("v_fullscreen"), ""),
                ("windowed", self.t("v_windowed"), ""),
            ],
            self.t("window_note"),
        );
        let r = slot(ui, 72.);
        self.choose(
            ui,
            cell(r, 0, 2),
            "resolution",
            ("resolution",
            "resolution_note"),
            "\u{e7f4}",
            true,
        );
        let right = cell(r, 1, 2);
        let p = ui.painter();
        let a = self.color();
        panel(p, right, a, false, false);
        let pos = right.left_center() + vec2(30., 0.);
        monitor(p, pos, 0, a);
        txt(
            p,
            pos + vec2(34., -12.),
            self.tr("Monitor", "Monitor", "Monitor"),
            desc(),
            c::SUB,
        );
        if let Some(hw) = &self.hw {
            fit(
                p,
                area(pos.x + 34., pos.y - 2., right.width() - 79., 24.),
                Align2::LEFT_CENTER,
                &format!("{} × {}   ·   {} Hz", hw.screen_w, hw.screen_h, hw.hz),
                face("head", 16.),
                c::WHITE,
            );
        }
        self.pad(ui);
        self.group(ui, self.t("rate"));
        self.options(
            ui,
            "frame_rate",
            &[
                ("30", "30 FPS", ""),
                ("40", "40 FPS", ""),
                ("60", "60 FPS", ""),
            ],
            self.t("rate_note"),
        );
        self.group(ui, self.t("exposure"));
        let mut step = (self.s.get("exposure").parse::<f32>().unwrap_or(0.) * 10.).round() as i32;
        let r = slot(ui, 82.);
        let bar = area(r.left() + 49., r.center().y - 3., r.width() - 182., 6.);
        let res = ui
            .interact(
                bar.expand2(vec2(9., 19.)),
                ui.scope_id().with("ev"),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
            .on_hover_text(self.t("exposure_note"));
        let old = step;
        if res.double_clicked() {
            step = 0;
        } else if (res.clicked() || res.dragged())
            && let Some(pt) = res.interact_pointer_pos()
        {
            step = (((pt.x - bar.left()) / bar.width() * 40.).round() as i32 - 20).clamp(-20, 20);
        }
        if res.has_focus() {
            step = (step
                + ui.input(|i| {
                    i.key_pressed(egui::Key::ArrowRight) as i32
                        - i.key_pressed(egui::Key::ArrowLeft) as i32
                }))
            .clamp(-20, 20);
        }
        if step != old {
            self.s.set(
                "exposure",
                if step == 0 {
                    "0".into()
                } else {
                    format!("{:.1}", step as f32 / 10.)
                },
            );
        }
        let p = ui.painter();
        panel(p, r, a, false, false);
        center(
            p,
            r.left_center() + vec2(24., 0.),
            "\u{e708}",
            icon(14.),
            c::SUB,
        );
        center(
            p,
            bar.right_center() + vec2(25., 0.),
            "\u{e706}",
            icon(16.),
            a,
        );
        for i in 0..=8 {
            let x = bar.left() + bar.width() * i as f32 / 8.;
            p.vline(
                x,
                bar.top() - 9.0..=bar.top() - 4.,
                Stroke::new(1., c::FIELD_LINE),
            );
        }
        let f = (step as f32 + 20.) / 40.;
        p.rect_filled(bar, 3., c::FIELD_LINE);
        if f > 0. {
            linear(
                p,
                area(bar.left(), bar.top(), bar.width() * f, 6.),
                Color32::from_rgb(125, 94, 255),
                a,
                false,
            );
        }
        let at = pos2(bar.left() + f * bar.width(), bar.center().y);
        p.circle_filled(at, 9., c::WHITE);
        p.circle_filled(at, 5., a);
        let reset = area(r.right() - 84., r.center().y - 18., 71., 36.);
        p.rect_filled(reset, 7., c::FIELD);
        center(
            p,
            reset.center(),
            &format!("{} EV", self.num(&format!("{:.1}", step as f32 / 10.))),
            face("head", 13.),
            c::WHITE,
        );
        if hit(ui, reset, "ev_reset")
            .on_hover_text(self.t("exposure_note"))
            .clicked()
        {
            self.s.set("exposure", "0");
        }
        self.pad(ui);
        banner(ui, self.t("live_note"), false);
    }
    pub(crate) fn set_profile(&mut self, id: profiles::Id) {
        let host = self.profile_host();
        profiles::apply(&mut self.s, id, &host);
    }
    /// Sets one picker's value; the console brings its own title options (PS5 Pro).
    pub(crate) fn set_choice(&mut self, key: &str, value: &str) {
        if key == "console" {
            let host = self.profile_host();
            let gone = profiles::set_console(&mut self.s, value, &host);
            self.write_title_options(&gone);
        } else {
            self.s.set(key, value);
        }
    }
    fn page_quality(&mut self, ui: &mut egui::Ui) {
        let fsr = play::has_fsr(self.root.layer.as_ref());
        let host = self.profile_host();
        let now = profiles::detect(&self.s, &host);
        let title = if now.is_none() {
            format!("{}  \u{b7}  {}", self.t("profiles"), self.t("prof_custom"))
        } else {
            self.t("profiles").to_owned()
        };
        self.group(ui, &title);
        let row = slot(ui, 80.);
        let count = profiles::PROFILES.len();
        for (i, prof) in profiles::PROFILES.iter().enumerate() {
            let r = cell(row, i, count);
            let tone = self.color();
            let tip = format!("{}\n\n{}", self.t(prof.tip), self.t("prof_note"));
            let res = hit(ui, r, prof.name).on_hover_text(tip);
            if res.clicked() {
                self.set_profile(prof.id);
            }
            let p = ui.painter();
            panel(p, r, tone, now == Some(prof.id), res.hovered());
            center(p, r.center() - vec2(0., 14.), prof.glyph, icon(18.), tone);
            fit(
                p,
                area(r.left() + 6., r.center().y + 4., r.width() - 12., 25.),
                Align2::CENTER_CENTER,
                self.t(prof.name),
                face("head", 15.),
                c::WHITE,
            );
        }
        ui.add_space(6.);
        let rr = slot(ui, 65.);
        if self.action(ui, rr, "suggest", (self.t("reco"), self.t("prof_reco_note")), "\u{e945}", self.hw.is_some()) {
            self.recommend(false);
        }
        self.pad(ui);
        self.group(ui, self.t("grp_aa"));
        let uses_fsr = fsr && self.s.get("upscaler") != "game taa";
        let note = if !self.has_rtx && play::helixsr_dll(self.root.layer.as_ref()).is_none() {
            "upscaler_note_hx"
        } else {
            "upscaler_note"
        };
        let row = slot(ui, 64.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "upscaler",
            ("upscaler",
            note),
            "\u{e740}",
            true,
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "fsr_version",
            ("fsr_version",
            "fsr_version_note"),
            "\u{e8b1}",
            // It is the upscaler's: DLSS and XeSS run without it.
            fsr && self.s.get("upscaler").starts_with("fsr "),
        );
        if !self.has_rtx && play::helixsr_k_dll(self.root.layer.as_ref()).is_some() {
            let r = slot(ui, 65.);
            self.choose(
                ui,
                r,
                "dlss_model",
                ("dlss_model",
                "dlss_model_note"),
                "\u{e7f4}",
                self.s.get("upscaler").starts_with("dlss "),
            );
        } else if !self.has_rtx && play::helixsr_dll(self.root.layer.as_ref()).is_some() {
            // HelixSR is there, its Preset K is not: where it is got.
            banner(ui, self.t("presetk_hint"), false);
        }
        let row = slot(ui, 64.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "sharpening",
            ("sharpening",
            "sharpening_note"),
            "\u{e71e}",
            uses_fsr,
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "frame_generation",
            ("framegen",
            "framegen_note"),
            "\u{e9d9}",
            uses_fsr,
        );
        // Only where it does something: the layer's own frame generation, as it runs here.
        let runs = play::fg_actual(
            self.s.get("frame_generation"),
            self.has_rtx,
            self.hw.as_ref().map(Hardware::is_intel),
            play::has_xess(self.root.layer.as_ref()),
            uses_fsr,
        );
        if play::fg_queue_applies(&runs.0) {
            let row = slot(ui, 64.);
            let was = self.s.on("fg_queue");
            self.switch(ui, row, "fg_queue", "fg_queue", "fg_queue_note", "\u{e9d9}");
            if !was && self.s.on("fg_queue") {
                // On with the answer to its warning.
                self.s.set("fg_queue", "off");
                self.ask(fmt(self.t("m_fg_queue"), &[self.t("fg_queue_warn")]), Kind::Warning, Then::FgQueue);
            }
            banner(ui, self.t("fg_queue_warn"), true);
            if let Some(dll) = play::other_dxgi(self.root.layer.as_ref()) {
                banner(ui, &fmt(self.t("fg_queue_dxgi"), &[dll]), true);
            }
        }
        // Simple lighting: the layer ignores it where ray tracing is used.
        let row = slot(ui, 64.);
        self.switch(
            ui,
            cell(row, 0, 2),
            "simple_light",
            "simple_light",
            "simple_light_note",
            "\u{e706}",
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "world_lod",
            ("beta_lod",
            "beta_lod_note"),
            "\u{e774}",
            true,
        );
        let row = slot(ui, 64.);
        for (i, (key, label, note)) in [
            ("draw_scale", "world_draw", "world_draw_note"),
            ("crowd_density", "world_crowd", "world_crowd_note"),
            ("traffic_density", "world_traffic", "world_traffic_note"),
        ]
        .into_iter()
        .enumerate()
        {
            self.choose(ui, cell(row, i, 3), key, (label, note), "\u{e774}", true);
        }
        if !fsr {
            banner(ui, self.t("no_fsr"), true);
        } else if uses_fsr && !self.s.get("upscaler").ends_with(" native") {
            banner(ui, self.t("upscaling_note"), false);
        }
        self.pad(ui);
        self.group(ui, self.t("grp_memory"));
        let row = slot(ui, 64.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "texture_detail",
            ("texture",
            "texture_note"),
            "\u{e91b}",
            true,
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "stream_budget",
            ("budget",
            "budget_note"),
            "\u{e950}",
            true,
        );
        let row = slot(ui, 64.);
        self.choose(ui, cell(row, 0, 2), "texture_memory", ("texture_memory", "texture_memory_note"), "\u{e950}", true);
        let r = slot(ui, 56.);
        if self.action(
            ui,
            r,
            "16gb",
            (self.t("beta_profile"),
            self.t("beta_apply")),
            "\u{e713}",
            true,
        ) {
            self.ask(
                self.t("beta_profile_note").to_string() + "\n\n" + self.t("beta_apply") + "?",
                Kind::Question,
                Then::Profile16,
            );
        }
    }
    fn page_controls(&mut self, ui: &mut egui::Ui) {
        self.group(ui, self.t("grp_input"));
        self.options(
            ui,
            "input",
            &[
                ("auto", self.t("v_auto"), "\u{e895}"),
                ("pad", self.t("v_pad"), "\u{e7fc}"),
                ("mnk", self.t("v_mnk"), "\u{e765}"),
            ],
            self.t("input_note"),
        );
        let row = slot(ui, 70.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "keyboard",
            ("keyboard",
            "keyboard_note"),
            "\u{e765}",
            true,
        );
        self.switch(
            ui,
            cell(row, 1, 2),
            "first_person",
            "first_person",
            "first_person_note",
            "\u{e7b3}",
        );
        self.pad(ui);
        self.group(ui, self.t("grp_mouse"));
        let row = slot(ui, 70.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "mouse_sens",
            ("sens",
            ""),
            "\u{e962}",
            true,
        );
        self.switch(
            ui,
            cell(row, 1, 2),
            "invert_y",
            "invert",
            "invert_note",
            "\u{e74a}",
        );
        self.pad(ui);
        self.group(ui, self.t("grp_pad"));
        let row = slot(ui, 70.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "prompts",
            ("prompts",
            "prompts_note"),
            "\u{e7fc}",
            true,
        );
        self.switch(
            ui,
            cell(row, 1, 2),
            "ds_triggers",
            "triggers",
            "triggers_note",
            "\u{e7fc}",
        );
        self.pad(ui);
        banner(ui, self.t("pad_note"), false);
    }
    fn page_advanced(&mut self, ui: &mut egui::Ui) {
        self.group(ui, self.t("grp_draws"));
        let row = slot(ui, 70.);
        self.choose(ui, cell(row, 0, 2), "recording_threads", ("beta_workers", "beta_workers_note"), "\u{e950}", true);
        // The game's async compute runs only with its own five threads: shown off and dimmed with more,
        // and with automatic, which is never five. The choice itself is kept, and is there again with five.
        let mut side = ui.new_child(egui::UiBuilder::new().max_rect(cell(row, 1, 2)));
        let five = self.s.get("recording_threads") == "5";
        let note = if five {
            "async_compute_note"
        } else {
            side.disable();
            "async_compute_five"
        };
        let on = five && self.s.on("async_compute");
        self.switch_value(&side, cell(row, 1, 2), "async_compute", "async_compute", note, "\u{e945}", on);
        let row = slot(ui, 70.);
        self.switch(ui, cell(row, 0, 2), "cpu_reuse", "beta_reuse", "beta_reuse_note", "\u{e895}");
        self.switch(ui, cell(row, 1, 2), "mesh_defer", "beta_defer", "beta_defer_note", "\u{e8b1}");
        self.pad(ui);
        self.group(ui, self.t("grp_pipelines"));
        let row = slot(ui, 70.);
        self.switch(
            ui,
            cell(row, 0, 2),
            "pipelines_at_menu",
            "all_pipes",
            "all_pipes_note",
            "\u{e713}",
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "pipeline_wait",
            ("wait",
            "wait_note"),
            "\u{e916}",
            true,
        );
        self.pad(ui);
        self.group(
            ui,
            &format!("{}  /  {}", self.t("grp_debug"), self.t("grp_audio")),
        );
        let row = slot(ui, 70.);
        self.choose(
            ui,
            cell(row, 0, 2),
            "perf_panel",
            ("perf", "perf_note"),
            "\u{e9d9}",
            true,
        );
        self.choose(
            ui,
            cell(row, 1, 2),
            "audio_lock",
            ("audio_lock",
            "audio_lock_note"),
            "\u{e767}",
            true,
        );
        let row = slot(ui, 70.);
        self.choose(ui, cell(row, 0, 2), "shader_notice", ("shader_notice", "shader_notice_note"), "\u{e7e7}", true);
        self.pad(ui);
        self.group(ui, self.t("extra_title"));
        let row = slot(ui, 54.);
        self.extra_field(ui, row);
        ui.label(RichText::new(self.t("extra")).font(desc()).color(c::SUB));
    }

    fn extra_field(&mut self, ui: &mut egui::Ui, row: Rect) {
        let marker = self.highlights.find(self.page, "extra");
        let p = ui.painter().clone();
        let paste = area(row.right() - 61., row.top() + 9., 51., 36.);
        let edge = marker.map_or(paste.left(), |f| f.badge(row, self.lang).left());
        let field = area(row.left() + 12., row.top() + 7., edge - row.left() - 22., 40.);
        let mut extra = self.s.get("extra").to_owned();
        panel(&p, row, self.color(), false, false);
        let input = ui.put(
            field,
            egui::TextEdit::singleline(&mut extra)
                .id_salt("vista-extra")
                .frame(egui::Frame::NONE)
                .desired_width(field.width())
                .hint_text("LARP_…")
                .font(body())
                .align(Align2::LEFT_CENTER),
        );
        let copy = hit(ui, paste, "paste_extra").on_hover_text(
            self.tr("Pegar desde el portapapeles", "Colar da área de transferência", "Paste from clipboard")
        );
        p.rect_filled(paste, 7., if copy.hovered() { c::FIELD_HOVER } else { c::FIELD });
        center(&p, paste.center(), "Ctrl+V", face("semibold", 12.), c::WHITE);
        if copy.clicked() {
            input.request_focus();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        if input.changed() {
            self.s.set("extra", extra.replace(['\r', '\n', '\0'], ""));
        }
        if let Some(feature) = marker {
            self.show_feature(ui, row, feature);
        }
    }
    fn page_tools(&mut self, ui: &mut egui::Ui) {
        self.update_center(ui);
        let layer = self.root.layer.clone();
        let mut act = "";
        let sharing = self.share_rx.is_some();
        let checking = self.check_rx.is_some() || self.check_fix_rx.is_some();
        let busy = self.task.is_some();
        // While the cache is being cleared: the files removed so far.
        let clearing = self.task.as_ref().filter(|t| matches!(t.work, Work::ClearCache)).map(|t| {
            let n = t.progress.lock().map(|p| p.clone()).unwrap_or_default();
            fmt(self.t("b_clearing"), &[if n.is_empty() { "0" } else { &n }])
        });
        let items = [
            ("saves", "t_saves", "b_open", "\u{e74e}"),
            ("logs", "t_logs", "b_open", "\u{e8a5}"),
            ("zip", "t_zip", "b_zip", "\u{e8b7}"),
            ("cache", "t_cache", "b_clear", "\u{e74d}"),
            ("export", "t_export", "b_export", "\u{e898}"),
            ("import", "t_import", "b_import", "\u{e896}"),
            ("check", "t_chk", "b_chk", "\u{e73e}"),
            ("page", "t_page", "b_open", "\u{e774}"),
            ("reset", "t_reset", "b_reset", "\u{e777}"),
        ];
        // Saves and logs, the zip and the cache, the settings' three (export, import, check), the page and the reset.
        for (i, pair) in [&items[0..2], &items[2..4], &items[4..7], &items[7..9]].into_iter().enumerate() {
            if i != 1 {
                self.group(
                    ui,
                    self.t(["grp_files", "", "grp_share", "grp_launcher"][i]),
                );
            }
            let row = slot(ui, 74.);
            for (j, &(op, key, button, gl)) in pair.iter().enumerate() {
                let r = cell(row, j, pair.len());
                let note = self.t(&format!("{key}_note"));
                let ready = (i != 2 || !(sharing || checking)) && (op != "cache" || !busy);
                let resp = if ready {
                    hit(ui, r, op)
                } else {
                    ui.interact(r, ui.scope_id().with(op), Sense::hover())
                };
                let p = ui.painter();
                let a = if op == "reset" || op == "cache" {
                    CORAL
                } else {
                    self.color()
                };
                panel(p, r, a, false, resp.hovered() && ready);
                center(
                    p,
                    r.left_center() + vec2(30., 0.),
                    gl,
                    icon(18.),
                    if ready { a } else { c::DIM },
                );
                fit(
                    p,
                    area(r.left() + 56., r.center().y - 24., r.width() - 72., 26.),
                    Align2::LEFT_CENTER,
                    self.t(key),
                    face("semibold", 15.5),
                    c::WHITE,
                );
                txt(
                    p,
                    r.left_center() + vec2(56., 12.),
                    match &clearing {
                        Some(text) if op == "cache" => text.as_str(),
                        _ => self.t(button).trim_end_matches(['.', '…']),
                    },
                    strong(),
                    a,
                );
                center(
                    p,
                    r.right_center() - vec2(20., -12.),
                    "\u{e72a}",
                    icon(10.),
                    a,
                );
                if resp.on_hover_text(note).clicked() && ready {
                    act = op;
                }
            }
        }
        // Automated logs (hidden only in a build made with no intake): off until the player says yes,
        // here or on Home's card; this switch is an answer too.
        if crate::support::URL.is_some() {
            self.group(ui, self.t("grp_support"));
            let row = slot(ui, 70.);
            let was = self.s.on("share_logs");
            self.switch(ui, row, "share_logs", "share_logs", "share_logs_note", "\u{eb51}");
            let now = self.s.on("share_logs");
            if now != was {
                self.answer_logs(now);
            }
        }
        if matches!(
            act,
            "logs" | "saves" | "zip" | "cache" | "export" | "import" | "check"
        ) && layer.is_none()
        {
            self.say(self.t("m_no_layer"), Kind::Warning);
            return;
        }
        match act {
            "logs" | "saves" => {
                if let Some(l) = layer {
                    let d = l.home.join(if act == "logs" { "logs" } else { "data" });
                    let _ = std::fs::create_dir_all(&d);
                    paths::open(&d.display().to_string());
                }
            }
            "zip" => self.report(None),
            "cache" => {
                if layer.is_some() {
                    if paths::game_running() {
                        self.say(self.t("m_close_game"), Kind::Warning);
                    } else {
                        self.ask(self.t("m_clear"), Kind::Question, Then::ClearCache);
                    }
                }
            }
            // A game that runs would write its files again.
            "reset" if paths::game_running() => self.say(self.t("m_close_game"), Kind::Warning),
            "reset" => self.ask(self.t("m_reset"), Kind::Question, Then::Reset),
            "export" | "import" => self.start_share(act == "export"),
            "check" => self.start_files_check(true),
            "page" => paths::open(paths::REPO_URL),
            _ => {}
        }
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;
    #[test]
    fn paste_button_requests_native_paste_and_field_accepts_text() {
        let dir = std::env::temp_dir().join(format!("vista-test-paste-{}", std::process::id()));
        let mut app = App::new(Root::at(&dir), Some("es".into()), Some(4));
        // The row's layout with its mark beside it (marks no longer show on a first open).
        app.highlights = Highlights::default();
        let ctx = egui::Context::default();
        fonts(&ctx);
        style(&ctx);
        let row = area(15., 25., 510., 54.);
        let pos = row.right_center() - vec2(34., 0.);
        let mut requested = false;
        for pressed in [None, Some(true), Some(false)] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            if let Some(pressed) = pressed {
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = ctx.run_ui(input, |ui| app.extra_field(ui, row));
            out.textures_delta.clear();
            requested |= out.viewport_output.values().any(|vp| {
                vp.commands
                    .iter()
                    .any(|cmd| matches!(cmd, egui::ViewportCommand::RequestPaste))
            });
        }
        assert!(requested);
        assert!(app.highlights.find(4, "extra").is_some());
        let mut input = egui::RawInput::default();
        let data = "LARP_MESH_SKIP_BINDS=0; LARP_CARD_TIMES=1";
        input.events.push(egui::Event::Paste(data.to_owned()));
        ctx.run_ui(input, |ui| app.extra_field(ui, row)).textures_delta.clear();
        assert_eq!(app.s.get("extra"), data);
    }
}

#[cfg(test)]
mod advanced_tests {
    use super::*;
    #[test]
    fn tab_goes_through_the_advanced_page_row_by_row() {
        let dir = std::env::temp_dir().join(format!("vista-test-advanced-{}", std::process::id()));
        let mut app = App::new(Root::at(&dir), Some("en".into()), Some(4));
        // With five threads the async compute switch can be reached too.
        app.s.set("recording_threads", "5");
        let ctx = egui::Context::default();
        fonts(&ctx);
        style(&ctx);
        let mut stops: Vec<Rect> = Vec::new();
        for frame in 0..10 {
            let mut input = egui::RawInput { screen_rect: Some(area(0., 0., 560., 700.)), ..Default::default() };
            if frame > 0 {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            ctx.run_ui(input, |ui| app.page_advanced(ui)).textures_delta.clear();
            if let Some(r) = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)) {
                stops.push(r.rect);
            }
        }
        // Threads and async compute, reuse and defer, at the menu and the wait, panel and audio, variables.
        assert_eq!(stops.len(), 9, "{stops:?}");
        for pair in stops[..8].chunks(2) {
            assert!(pair[0].right() < pair[1].left() && (pair[0].center().y - pair[1].center().y).abs() < 30., "{pair:?}");
        }
        for (a, b) in stops.iter().step_by(2).zip(stops.iter().skip(2).step_by(2)) {
            assert!(a.bottom() < b.top(), "{a:?} {b:?}");
        }
    }
}
