// Release notes for the UI. Keep the revision unchanged until that control changes again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChangeKind {
    New,
    Improved,
}

#[derive(Clone, Copy)]
struct Feature {
    page: usize,
    key: &'static str,
    revision: &'static str,
    kind: ChangeKind,
}

const FEATURES: &[Feature] = &[
    Feature {
        page: 4,
        key: "extra",
        revision: "3.0.4",
        kind: ChangeKind::Improved,
    },
    Feature {
        page: 4,
        key: "mesh_defer",
        revision: "3.0.2",
        kind: ChangeKind::New,
    },
    Feature {
        page: 5,
        key: "update_check",
        revision: "3.0.2",
        kind: ChangeKind::Improved,
    },
    Feature {
        page: 5,
        key: "auto_install",
        revision: "3.1.1",
        kind: ChangeKind::New,
    },
    Feature {
        page: 9,
        key: "achievement_popup",
        revision: "3.1.0",
        kind: ChangeKind::New,
    },
    Feature {
        page: 0,
        key: "discord",
        revision: "3.1.1",
        kind: ChangeKind::New,
    },
];

#[derive(Default)]
struct Highlights {
    seen: std::collections::BTreeMap<String, String>,
    /// What the file holds: `seen`, and the marks of every page opened in this run. Those stay
    /// on screen until the launcher closes, and are gone at its next start.
    kept: std::collections::BTreeMap<String, String>,
    /// The launcher's version: a mark shows only while it is of the series (major.minor) the
    /// feature came in. Empty: every unseen mark shows (the tests).
    current: String,
}

impl Highlights {
    /// The marks for this launcher. A first open (no launcher.ini) shows none: for a new player
    /// every control is new, so they are all taken as seen, and kept so.
    fn load(dir: &std::path::Path, first_open: bool) -> Self {
        Self::load_as(dir, first_open, crate::update::VISTA)
    }

    fn load_as(dir: &std::path::Path, first_open: bool, current: &str) -> Self {
        let file = dir.join("LumeVista.seen");
        let mut seen: std::collections::BTreeMap<String, String> = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if first_open && !file.is_file() {
            for f in FEATURES {
                seen.insert(f.key.into(), f.revision.into());
            }
            if let Ok(bytes) = serde_json::to_vec(&seen) {
                let _ = std::fs::write(&file, bytes);
            }
        }
        Self { kept: seen.clone(), seen, current: current.into() }
    }

    /// "3.0" of "3.0.4".
    fn series(version: &str) -> &str {
        version.match_indices('.').nth(1).map_or(version, |(i, _)| &version[..i])
    }

    /// The player opened `page`: its marks have been shown, so they are not shown at the next
    /// start. Nothing is written when the page has none left. A failed write is tried again
    /// at the page's next visit in a later run; the marks only show once more.
    fn visit(&mut self, dir: &std::path::Path, page: usize) {
        let mut changed = false;
        for f in FEATURES.iter().filter(|f| f.page == page) {
            if self.kept.get(f.key).map(String::as_str) != Some(f.revision) {
                self.kept.insert(f.key.into(), f.revision.into());
                changed = true;
            }
        }
        if changed && let Ok(bytes) = serde_json::to_vec(&self.kept) {
            let _ = std::fs::write(dir.join("LumeVista.seen"), bytes);
        }
    }

    fn pending(&self, feature: &Feature) -> bool {
        self.seen.get(feature.key).map(String::as_str) != Some(feature.revision)
            && (self.current.is_empty() || Self::series(&self.current) == Self::series(feature.revision))
    }

    fn find(&self, page: usize, key: &str) -> Option<Feature> {
        FEATURES
            .iter()
            .copied()
            .find(|f| f.page == page && f.key == key && self.pending(f))
    }

    fn tab(&self, page: usize) -> Option<ChangeKind> {
        FEATURES
            .iter()
            .filter(|f| f.page == page && self.pending(f))
            .map(|f| f.kind)
            .max_by_key(|k| *k == ChangeKind::New)
    }

    fn dismiss(&mut self, dir: &std::path::Path, feature: Feature) -> std::io::Result<()> {
        self.seen
            .insert(feature.key.into(), feature.revision.into());
        self.kept
            .insert(feature.key.into(), feature.revision.into());
        std::fs::write(dir.join("LumeVista.seen"), serde_json::to_vec(&self.kept)?)
    }
}

impl ChangeKind {
    fn color(self) -> Color32 {
        match self {
            Self::New => Color32::from_rgb(255, 200, 104),
            Self::Improved => Color32::from_rgb(255, 130, 162),
        }
    }

    fn label(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Self::New, Lang::Es) => "NUEVO",
            (Self::New, Lang::Pt) => "NOVO",
            (Self::New, _) => "NEW",
            (Self::Improved, Lang::Es) => "MEJORA",
            (Self::Improved, Lang::Pt) => "MELHORIA",
            (Self::Improved, _) => "UPDATED",
        }
    }

    fn dot(self, p: &egui::Painter, at: Pos2) {
        let color = self.color();
        for (r, alpha) in [(7., 0.08), (5., 0.19), (3., 1.)] {
            p.circle_filled(at, r, color.gamma_multiply(alpha));
        }
    }
}

impl Feature {
    fn badge(self, r: Rect, lang: Lang) -> Rect {
        let w = match (self.kind, lang) {
            (ChangeKind::New, Lang::En) => 57.,
            (ChangeKind::New, _) => 70.,
            (ChangeKind::Improved, Lang::Es) => 76.,
            (ChangeKind::Improved, _) => 87.,
        };
        area(r.right() - 69. - w, r.center().y - 12., w, 24.)
    }

    fn draw(self, ui: &egui::Ui, r: Rect, lang: Lang, hint: &str) -> bool {
        let p = ui.painter();
        let badge = self.badge(r, lang);
        let response = hit(ui, badge, ("seen", self.key)).on_hover_text(hint);
        let tone = self.kind.color();
        // Keep the glow static so an idle launcher needs no animation frames.
        for (grow, alpha) in [(2.5, 0.08), (1.5, 0.16), (0., 0.98), (-1.5, 0.13)] {
            p.rect_stroke(
                r.expand(grow),
                11. + grow,
                Stroke::new(1.5, tone.gamma_multiply(alpha)),
                StrokeKind::Inside,
            );
        }
        let fill = if response.hovered() { c::WHITE } else { tone };
        p.rect_filled(badge, 12., fill);
        center(
            p,
            badge.center() - vec2(7., 0.),
            self.kind.label(lang),
            face("head", 10.),
            c::BASE,
        );
        let cross = badge.right_center() - vec2(12., 0.);
        for d in [vec2(3., 3.), vec2(3., -3.)] {
            p.line_segment([cross - d, cross + d], Stroke::new(1.5, c::BASE));
        }
        response.clicked()
    }
}

impl App {
    fn show_feature(&mut self, ui: &egui::Ui, r: Rect, feature: Feature) {
        let hint = self.tr(
            "Marcar como visto sin cambiar el ajuste",
            "Marcar como visto sem alterar a opção",
            "Mark as seen without changing this setting",
        );
        if feature.draw(ui, r, self.lang, hint) {
            if self.highlights.dismiss(&self.root.dir, feature).is_err() {
                self.say(
                    self.tr(
                        "Marca oculta solo durante esta sesión.",
                        "Marca oculta apenas nesta sessão.",
                        "Badge hidden for this session only.",
                    ),
                    Kind::Warning,
                );
            }
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod highlight_tests {
    use super::*;

    #[test]
    fn only_affected_tabs_are_marked() {
        let marks = Highlights::default();
        for page in 0..8 {
            assert_eq!(
                marks.tab(page).is_some(),
                FEATURES.iter().any(|f| f.page == page)
            );
        }
    }

    #[test]
    fn a_new_player_and_an_older_series_show_no_marks() {
        let dir = std::env::temp_dir().join(format!("lumegx-marks-new-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = Highlights::load_as(&dir, true, "");
        assert!(FEATURES.iter().all(|f| !fresh.pending(f)), "nothing is new to a new player");
        assert!(Highlights::load_as(&dir, false, "").find(4, "mesh_defer").is_none(), "and that is kept");
        std::fs::remove_dir_all(&dir).unwrap();
        let mut later = Highlights { current: "9.9.0".into(), ..Highlights::default() };
        assert!(FEATURES.iter().all(|f| !later.pending(f)), "marks of an older series are gone");
        later.current = format!("{}.9", Highlights::series(FEATURES[0].revision));
        assert!(later.pending(&FEATURES[0]), "and show within their own");
    }

    #[test]
    fn an_opened_page_keeps_its_marks_for_this_run_only() {
        let dir = std::env::temp_dir().join(format!("lumegx-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut marks = Highlights::load_as(&dir, false, "");
        marks.visit(&dir, 4);
        assert!(marks.find(4, "mesh_defer").is_some(), "still shown in this run");
        let next = Highlights::load_as(&dir, false, "");
        assert!(next.find(4, "mesh_defer").is_none(), "gone at the next start");
        assert!(next.find(4, "extra").is_none());
        assert!(next.find(5, "update_check").is_some(), "a page never opened keeps its mark");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_revision_brings_back_a_seen_control() {
        let mut marks = Highlights::default();
        let original = FEATURES[0];
        marks
            .seen
            .insert(original.key.into(), original.revision.into());
        assert!(!marks.pending(&original));
        assert!(marks.pending(&Feature {
            revision: "next",
            ..original
        }));
    }

    #[test]
    fn badge_text_fits_each_language() {
        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.run_ui(Default::default(), |ui| {
            for f in FEATURES {
                for lang in [Lang::Es, Lang::Pt, Lang::En] {
                    let width = f.badge(area(0., 0., 520., 64.), lang).width();
                    let text = f.kind.label(lang);
                    let size = ui
                        .painter()
                        .layout_no_wrap(text.into(), face("head", 10.), c::BASE)
                        .size();
                    assert!(size.x + 29. <= width, "{text}: {}", size.x);
                }
            }
        }).textures_delta.clear();
    }

    #[test]
    fn badge_click_persists_without_toggling() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "vista-marks-{}-{}-",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir)?;
        let mut app = App::new(Root::at(&dir), Some("es".into()), Some(4));
        // As a launcher that has run before and is of the marks' series (a first open shows none).
        app.highlights = Highlights::default();
        let ctx = egui::Context::default();
        fonts(&ctx);
        style(&ctx);
        let row = area(20., 20., 510., 64.);
        let feature = app.highlights.find(4, "mesh_defer").unwrap();
        let original = app.s.clone();
        let click = |app: &mut App, pos| {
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
                ctx.run_ui(input, |ui| {
                    app.switch(
                        ui,
                        row,
                        "mesh_defer",
                        "beta_defer",
                        "beta_defer_note",
                        "\u{e8b1}",
                    );
                }).textures_delta.clear();
            }
        };
        click(&mut app, row.right_center() - vec2(34., 0.));
        assert_ne!(app.s.on("mesh_defer"), original.on("mesh_defer"));
        assert!(app.highlights.pending(&feature));
        app.s = original.clone();
        click(
            &mut app,
            feature.badge(row, Lang::Es).right_center() - vec2(12., 0.),
        );
        assert!(app.s == original);
        let restored = Highlights::load_as(&dir, false, "");
        assert!(!restored.pending(&feature));
        assert!(restored.tab(5).is_some());
        assert!(!dir.join("launcher.ini").exists());
        std::fs::remove_file(dir.join("LumeVista.seen"))?;
        std::fs::remove_dir(dir)
    }
}
