// Community is a reader. Text from GitHub is always drawn as plain text.
use crate::community::{self as feed, Item, Snapshot};
#[derive(Default)]
struct News {
    art: Option<egui::TextureHandle>,
    data: Snapshot,
    busy: Option<Receiver<Option<Snapshot>>>,
    failed: bool,
    tab: usize,
    kind: usize,
    manual: bool,
    selected: String,
    query: String,
    my_gpu: bool,
    last_try: u64,
    entered: bool,
    topic: u64,
    rev: u32,
}
impl News {
    fn fetch(&mut self, ctx: &egui::Context) {
        if self.busy.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let wake = ctx.clone();
        self.last_try = feed::now();
        self.failed = false;
        self.busy = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(feed::fetch().ok());
            wake.request_repaint();
        });
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if !self.entered {
            self.data = Snapshot::load();
            self.entered = true;
            self.last_try = self.data.time.min(feed::now());
        }
        if feed::now().saturating_sub(self.last_try) >= feed::HOUR {
            self.fetch(ctx);
        }
        if let Some(rx) = &self.busy {
            match rx.try_recv() {
                Ok(Some(snapshot)) => {
                    self.data = snapshot;
                    self.busy = None;
                    self.rev += 1;
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.busy = None;
                    self.failed = true;
                }
                Err(_) => ctx.request_repaint_after(std::time::Duration::from_millis(150)),
            }
        }
    }
    fn reset(&mut self) {
        self.topic = 0;
        self.rev += 1;
        self.selected.clear();
    }
}
fn date_short(s: &str) -> String {
    match (s.get(8..10), s.get(5..7), s.get(0..4)) {
        (Some(d), Some(m), Some(y)) => format!("{d}/{m}/{y}"),
        _ => String::new(),
    }
}
fn label_cut(p: &egui::Painter, r: Rect, t: &str, f: FontId, color: Color32) {
    let mut s = t.chars().take(105).collect::<String>();
    if p.layout_no_wrap(s.clone(), f.clone(), color).size().x > r.width() {
        let chars: Vec<_> = s.char_indices().map(|x| x.0).collect();
        let cut = chars.partition_point(|&i| {
            p.layout_no_wrap(s[..i].to_string(), f.clone(), color)
                .size()
                .x
                < r.width() - 16.
        });
        s.truncate(chars[cut.saturating_sub(1)]);
        s.push('…');
    }
    txt(&p.with_clip_rect(r), r.left_center(), &s, f, color);
}
fn tint(g: usize) -> Color32 {
    [
        CORAL,
        Color32::from_rgb(255, 131, 102),
        Color32::from_rgb(98, 201, 255),
        Color32::from_rgb(196, 145, 255),
        Color32::from_rgb(87, 222, 193),
    ][g.min(4)]
}
fn group_icon(g: usize) -> &'static str {
    ["\u{e8a9}", "\u{e896}", "\u{e943}", "\u{e8b1}", "\u{e8bd}"][g.min(4)]
}
fn source_button(ui: &egui::Ui, r: Rect, title: &str, url: &str, main: bool) {
    if !feed::safe(url) {
        return;
    }
    let resp = hit(ui, r, ("source", url)).on_hover_text(url);
    let p = ui.painter();
    if main {
        gradient_btn(
            p,
            r,
            if resp.hovered() {
                c::ACCENT_HOVER
            } else {
                PINK
            },
            CORAL,
        );
    } else {
        panel(p, r, c::SUB, false, resp.hovered());
    }
    fit(
        p,
        r.shrink2(vec2(12., 2.)),
        Align2::CENTER_CENTER,
        title,
        face("head", 13.),
        c::WHITE,
    );
    if resp.clicked() {
        paths::open(url);
    }
}
impl App {
    fn news_tag(&self, r: &Item) -> &'static str {
        match r.tag.as_str() {
            "stable" => self.tr("Estable", "Estável", "Stable"),
            "beta" => "Beta",
            "pr" => self.tr("Propuesta", "Proposta", "Proposal"),
            "merged" => self.tr("Integrado", "Integrado", "Merged"),
            "closed" => self.tr("Sin integrar", "Não integrado", "Unmerged"),
            "author" => self.tr("Autor del port", "Autor do port", "Maintainer"),
            "commit" => "Commit",
            "fork" => "Fork",
            "crash" => self.tr("Fallo reportado", "Falha relatada", "Crash report"),
            "reply" => self.tr("Comentario", "Comentário", "Comment"),
            _ => self.tr("Informe", "Relato", "Report"),
        }
    }
    fn news_title(&self, r: &Item) -> String {
        let tr = |a, b, c| self.tr(a, b, c);
        if r.group == 1 {
            return format!("LumeGX  {}", r.title);
        }
        if r.group == 3 {
            return format!("{}  /  {}", r.by, r.title);
        }
        if r.url.ends_with("#issuecomment-7674258801") {
            return tr(
                "FPS con y sin generación de fotogramas",
                "FPS com e sem geração de quadros",
                "Frame generation on vs. off",
            )
            .into();
        }
        if r.url.ends_with("#issuecomment-7655574661") {
            return tr(
                "SonicRaT prueba HelixSR en ciudad",
                "SonicRaT testa HelixSR na cidade",
                "SonicRaT tests HelixSR in traffic",
            )
            .into();
        }
        if r.url.ends_with("#issuecomment-7649824785") {
            return tr(
                "CopperMine retira la propuesta #25",
                "CopperMine retira a proposta #25",
                "CopperMine withdraws PR #25",
            )
            .into();
        }
        if r.tag == "crash" {
            let version = r
                .body
                .lines()
                .find(|s| s.starts_with("LumeGX "))
                .unwrap_or("LumeGX");
            let hardware = if r.gpu.is_empty() {
                String::new()
            } else {
                format!("   ·   {}", r.gpu)
            };
            return format!("{}{}   ·   #{}", version, hardware, r.count);
        }
        if matches!(r.tag.as_str(), "reply" | "author") {
            return format!(
                "#{}  ·  {}",
                r.count,
                r.body.lines().next().unwrap_or(&r.title)
            );
        }
        r.title.clone()
    }
    fn news_note(&self, r: &Item) -> &'static str {
        let tr = |a, b, c| self.tr(a, b, c);
        // Notes are scoped to a release, a particular fork SHA or a single report.
        let u = &r.url;
        if u.ends_with("/releases/tag/v1.0.8-beta.2") { return self.beta2_summary(); }
        if u.ends_with("/releases/tag/v1.0.8-beta.1") {
            return tr(
                "La beta reutiliza memoria, evita llamadas repetidas a Direct3D 12 y aclara interiores. El equipo midió 17,73 FPS de mediana en una RX 5700 XT sin generación de fotogramas. Falta comparar la misma escena con 1.0.7.",
                "A beta reutiliza memória, evita chamadas repetidas ao Direct3D 12 e clareia interiores. A equipe mediu mediana de 17,73 FPS na RX 5700 XT sem geração de quadros. Falta comparar a mesma cena com a 1.0.7.",
                "This beta reuses memory, skips redundant Direct3D 12 calls and brightens interiors. The team measured 17.73 median FPS on an RX 5700 XT without frame generation. A matched comparison with 1.0.7 is still pending.",
            );
        }
        if u.ends_with("b64996a9ac47fe3311b04f45bcfd2f3ba99e22d0") {
            return tr(
                "SonicRaT agrupa hasta 128 ejecuciones de malla y reduce esperas. Según el autor, el cambio de lote aporta entre 1,5 y 2,5 FPS en ciudad con la RX 5700 XT. También desactiva efectos de niebla e iluminación.",
                "SonicRaT agrupa até 128 execuções de malha e reduz esperas. O autor relata ganho de 1,5 a 2,5 FPS na cidade com a RX 5700 XT. Também desativa efeitos de neblina e iluminação.",
                "SonicRaT batches up to 128 mesh executions and reduces stalls. The author reports 1.5–2.5 extra FPS in city scenes on the RX 5700 XT. Some fog and lighting effects are disabled.",
            );
        }
        if u.ends_with("c48163c4ba9afc6ce87d0b98da3aa60271e7cdbf") {
            return tr(
                "Tres perfiles para la RX 5700. Los valores de FPS son límites configurados. El cambio afecta al lanzador y no aporta mediciones de rendimiento.",
                "Três perfis para RX 5700. Os valores de FPS são limites configurados. A mudança no launcher não inclui medições de desempenho.",
                "Three RX 5700 presets. FPS values are configured caps. The launcher changes do not include benchmarks.",
            );
        }
        if u.ends_with("226bcf289bed221008e3c565faf115011b504a25")
            || u.ends_with("/pull/25")
            || u.ends_with("#issuecomment-7649824785")
        {
            return tr(
                "Intentaba solapar tareas de CPU y GPU. El autor retiró la propuesta #25 porque no compilaba con la versión 1.0.7.",
                "Tentativa de sobrepor tarefas de CPU e GPU. O autor retirou a proposta #25 porque ela não compilava na versão 1.0.7.",
                "An attempt to overlap CPU work with GPU execution. The author withdrew PR #25 because it would not build against 1.0.7.",
            );
        }
        if u.ends_with("57583ca25f534e9a97738c1770de3a5f91aa509d")
            || u.ends_with("d473b0a441c63c4b096be8c16a5ea36327d72b67")
        {
            return tr(
                "Prueba independiente de coordenadas baricéntricas mediante AMD AGS. Sirve para explorar la compatibilidad. Queda por demostrar si mejora la imagen o los FPS del juego.",
                "Teste independente de coordenadas baricêntricas com AMD AGS. Avalia compatibilidade. O impacto na imagem e nos FPS do jogo ainda não foi demonstrado.",
                "Standalone AMD AGS barycentrics test. This explores compatibility. In-game image quality and FPS improvements have yet to be demonstrated.",
            );
        }
        if u.ends_with("#issuecomment-7674258801") {
            return tr(
                "RX 5600 XT · Beta 1.0.8 · 1080p con FSR equilibrado. El usuario comunica 10–15 FPS sin generación y 25–30 con ella. También describe tirones intermitentes.",
                "RX 5600 XT · Beta 1.0.8 · 1080p com FSR equilibrado. O usuário relata 10–15 FPS sem geração e 25–30 com ela. Também notou travamentos intermitentes.",
                "RX 5600 XT · 1.0.8 beta · 1080p FSR Balanced. The user reports 10–15 FPS without frame generation and 25–30 with it, plus occasional stutters.",
            );
        }
        if u.ends_with("#issuecomment-7655574661") {
            return tr(
                "El autor comunica 26–28 FPS con tráfico y 30 en interiores con HelixSR en su versión para la RX 5700 XT. En este comentario no especifica la resolución ni la generación de fotogramas.",
                "O autor relata 26–28 FPS no trânsito e 30 em interiores com HelixSR na RX 5700 XT. O comentário não informa a resolução nem a geração de quadros.",
                "The author reports 26–28 FPS in traffic and 30 indoors using HelixSR on the RX 5700 XT. This comment does not specify resolution or frame generation.",
            );
        }
        if r.tag == "crash" {
            return tr(
                "El usuario ha comunicado un cierre inesperado. Este informe por sí solo no confirma la causa ni la frecuencia del fallo.",
                "O usuário relatou um fechamento inesperado. O relato não confirma a causa nem a frequência da falha.",
                "A user reported a crash. This report alone cannot establish its cause or frequency.",
            );
        }
        if r.group == 3 {
            return tr(
                "Rama con cambios propios respecto al proyecto original. Revisa las diferencias y las pruebas antes de valorar su rendimiento.",
                "Ramo com mudanças próprias em relação ao original. Confira as diferenças e os testes antes de avaliar o desempenho.",
                "This branch contains changes beyond the original project. Check the diff and test results before assessing performance.",
            );
        }
        ""
    }
    fn news(&mut self, ui: &mut egui::Ui) {
        self.news.poll(ui.ctx());
        let r = ui.max_rect();
        let short = r.height() < 540.;
        let w = r.width();
        let pad = if w < 1020. { 21. } else { 32. };
        let hh = if short { 87. } else { 122. };
        let banner = area(r.left(), r.top(), w, hh);
        let texture = self
            .news
            .art
            .get_or_insert_with(|| {
                let pic = image::load_from_memory(include_bytes!("../assets/airwaves.jpg"))
                    .unwrap()
                    .into_rgba8();
                ui.ctx().load_texture(
                    "radio",
                    egui::ColorImage::from_rgba_unmultiplied(
                        [pic.width() as usize, pic.height() as usize],
                        pic.as_raw(),
                    ),
                    egui::TextureOptions::LINEAR,
                )
            })
            .id();
        let p = ui.painter();
        let left = r.left() + pad;
        let right = r.right() - pad;
        let cy = banner.center().y;
        // The picture keeps its shape: the band of it the banner's shape takes, around the
        // tower's dishes, cropped rather than squeezed.
        let band = (1672. * hh / (941. * w)).min(1.);
        let top = (0.40 - band / 2.).clamp(0., 1. - band);
        p.image(texture, banner, area(0., top, 1., band), c::WHITE);
        linear(p, banner, shade(255), shade(0), false);
        linear(p, banner, shade(0), shade(132), true);
        let title = self.tr("COMUNIDAD", "COMUNIDADE", "COMMUNITY");
        txt(
            p,
            pos2(left, cy - 12.),
            title,
            face("poster", if short { 36. } else { 48. }),
            c::WHITE,
        );
        let last = &self.news.data.local;
        let when = if last.len() == 15 && last.is_ascii() {
            format!(
                "{}/{}  ·  {}:{}",
                &last[6..8],
                &last[4..6],
                &last[9..11],
                &last[11..13]
            )
        } else {
            String::new()
        };
        let busy = self.news.busy.is_some();
        let state = if busy {
            self.tr(
                "Consultando GitHub…",
                "Consultando GitHub…",
                "Checking GitHub…",
            )
        } else if self.news.failed {
            self.tr(
                "Sin conexión o límite de GitHub",
                "Sem conexão ou limite do GitHub",
                "Offline or GitHub limit",
            )
        } else if self.news.data.missed > 0 {
            self.tr("Consulta parcial", "Consulta parcial", "Partial refresh")
        } else {
            self.tr("Última consulta", "Última consulta", "Last checked")
        };
        let dot = if busy {
            GOLD
        } else if self.news.failed || self.news.data.missed > 0 {
            CORAL
        } else {
            c::GOOD
        };
        let y = cy + if short { 21. } else { 28. };
        p.circle_filled(pos2(left + 4., y), 3.7, dot);
        txt(
            p,
            pos2(left + 17., y),
            &format!("GitHub   /   LumeGX-RDNA1      ·      {state}   {when}"),
            face("semibold", 12.5),
            c::TEXT,
        );
        let refresh = area(right - 159., cy - 20., 159., 40.);
        let resp = hit(ui, refresh, "fetch");
        let remain = self
            .news
            .last_try
            .saturating_add(120)
            .saturating_sub(feed::now());
        let delay = remain > 0 && self.news.manual;
        if delay {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(1));
        }
        p.rect_filled(
            refresh,
            9.,
            if resp.hovered() { c::FIELD } else { shade(226) },
        );
        p.rect_stroke(refresh, 9., Stroke::new(1., white(70)), StrokeKind::Inside);
        center(
            p,
            refresh.left_center() + vec2(23., 0.),
            "\u{e72c}",
            icon(12.),
            CORAL,
        );
        let caption = if busy {
            self.tr("Cargando…", "Carregando…", "Loading…").to_string()
        } else if delay {
            format!("{}  {remain} s", self.tr("Espera", "Aguarde", "Retry in"))
        } else {
            self.tr("Actualizar lista", "Atualizar lista", "Refresh feed")
                .into()
        };
        center(
            p,
            refresh.center() + vec2(12., 0.),
            &caption,
            face("head", 13.),
            c::WHITE,
        );
        let tip = self.tr(
            "Consulta las publicaciones públicas de GitHub. No instala nada.",
            "Consulta publicações públicas do GitHub. Não instala nada.",
            "Checks public GitHub posts. Nothing is installed.",
        );
        if resp.on_hover_text(tip).clicked() && !delay {
            self.news.manual = true;
            self.news.fetch(ui.ctx());
        }
        // The Lab is retired: its button is there only for a player with a Lab save to bring home.
        let lab_left = lab::left(&self.root);
        if !lab_left && self.news.tab == 5 {
            self.news.tab = 0;
        }
        if lab_left {
            let lab_btn=area(refresh.left()-174.,refresh.top(),162.,40.);
            let lr=hit(ui,lab_btn,"open-lab");
            p.rect_filled(lab_btn,9.,if lr.hovered(){c::FIELD}else{c::CARD});
            p.rect_stroke(lab_btn,9.,Stroke::new(1.,if self.news.tab==5{CORAL}else{c::FIELD_LINE}),StrokeKind::Inside);
            center(p,lab_btn.left_center()+vec2(21.,0.),"\u{e74e}",icon(14.),CORAL);
            center(p,lab_btn.center()+vec2(9.,0.),self.lab_title(),face("head",14.),c::WHITE);
            if lr.clicked(){
                self.news.tab=5;self.news.reset();
            }
        }
        let nav = area(left, banner.bottom() + 9., right - left, 42.);
        let names = [
            self.tr("Resumen", "Resumo", "Overview"),
            self.tr("Versiones", "Versões", "Releases"),
            self.tr("Código", "Código", "Code"),
            "Forks",
            self.tr("Experiencias", "Experiências", "Reports"),
        ];
        let mut x = left;
        for (i, name) in names.iter().enumerate() {
            let font = face("semibold", if w < 980. { 13. } else { 14. });
            let width = p
                .layout_no_wrap(name.to_string(), font.clone(), c::WHITE)
                .size()
                .x
                + if w < 990. { 20. } else { 31. };
            let tab = area(x, nav.top() + 3., width, 36.);
            let resp = hit(ui, tab, ("tab", i));
            if resp.clicked() {
                self.news.tab = i;
                self.news.kind = 0;
                self.news.reset();
            }
            let active = self.news.tab == i;
            if active || resp.hovered() {
                p.rect_filled(
                    tab,
                    8.,
                    if active {
                        tint(i).gamma_multiply(0.18)
                    } else {
                        c::FIELD
                    },
                );
            }
            center(
                p,
                tab.center(),
                name,
                font,
                if active { tint(i) } else { c::TEXT },
            );
            x += width + 3.;
        }
        if self.news.tab==5 {
            txt(p,pos2(x+10.,nav.center().y),self.lab_title(),strong(),CORAL);
            self.lab_home(ui,Rect::from_min_max(pos2(left,nav.bottom()+7.),pos2(right,r.bottom()-12.)));
            return;
        }
        let gpu = area(right - 117., nav.top() + 4., 117., 34.);
        let model = self.hw.as_ref().map(|h|feed::gpu(&h.gpu)).unwrap_or_default();
        let h = hit(ui, gpu, "gpu_filter");
        if h.clicked() {
            self.news.my_gpu = !self.news.my_gpu;
            self.news.reset();
        }
        let only = self.news.my_gpu;
        p.rect_filled(
            gpu,
            8.,
            if only {
                c::ACCENT
            } else if h.hovered() {
                c::FIELD
            } else {
                c::CARD
            },
        );
        p.rect_stroke(
            gpu,
            8.,
            Stroke::new(1., if only { c::ACCENT } else { c::FIELD_LINE }),
            StrokeKind::Inside,
        );
        center(
            p,
            gpu.left_center() + vec2(16., 0.),
            if only { "\u{e73e}" } else { "\u{e71c}" },
            icon(10.),
            c::TEXT,
        );
        center(
            p,
            gpu.center() + vec2(11., 0.),
            if model.is_empty() { self.tr("Con GPU","Com GPU","GPU reports") } else { &model },
            face("semibold", 12.5),
            c::TEXT,
        );
        let sr = area(
            x.max(gpu.left() - 253.),
            nav.top() + 4.,
            (gpu.left() - x - 10.).min(243.),
            34.,
        );
        let hint = self.tr(
            "Buscar usuario o tema…",
            "Buscar usuário ou tema…",
            "Search user or topic…",
        );
        let edit = ui.put(
            sr,
            egui::TextEdit::singleline(&mut self.news.query)
                .desired_width(sr.width() - 20.)
                .margin(vec2(10., 6.))
                .align(Align2::LEFT_CENTER)
                .hint_text(hint)
                .font(body())
                .char_limit(90),
        );
        if edit.changed() {
            self.news.reset();
        }
        let top = nav.bottom() + 10.;
        let height = r.bottom() - top - 16.;
        let lw = ((right - left) * 0.43).min(620.);
        let list = area(left, top, lw, height);
        let detail = area(list.right() + 16., top, right - list.right() - 16., height);
        let query = self.news.query.trim().to_lowercase();
        let topic = self.news.topic;
        let reports = self.news.tab == 4 && topic == 0;
        if reports {
            let filter_names = [
                self.tr("Todo", "Tudo", "All"),
                "FPS",
                self.tr("Fallos", "Falhas", "Crashes"),
                self.tr("Autor", "Autor", "Maintainer"),
            ];
            let mut fx = left;
            for (i, key) in filter_names.iter().enumerate() {
                let w = ui
                    .painter()
                    .layout_no_wrap(key.to_string(), strong(), c::WHITE)
                    .size()
                    .x
                    + 18.;
                let b = area(fx, list.top() - 3., w, 24.);
                let h = hit(ui, b, ("report_filter", i));
                if h.clicked() {
                    self.news.kind = i;
                    self.news.reset();
                }
                let chosen = self.news.kind == i;
                if chosen || h.hovered() {
                    ui.painter().rect_filled(
                        b,
                        6.,
                        if chosen {
                            c::GOOD.gamma_multiply(0.13)
                        } else {
                            c::FIELD
                        },
                    );
                }
                center(
                    ui.painter(),
                    b.center(),
                    key,
                    strong(),
                    if chosen { c::GOOD } else { c::SUB },
                );
                fx += w + 5.;
            }
        }
        let mut rows: Vec<usize> = self
            .news
            .data
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                if topic != 0 {
                    return item.group == 4 && item.count == topic;
                }
                if reports {
                    match self.news.kind {
                        1 => {
                            let src = if item.tag == "issue" {
                                format!("{} {}", item.title, item.body)
                            } else {
                                item.body.clone()
                            };
                            if matches!(item.tag.as_str(), "author" | "crash")
                                || !feed::reports_fps(&src)
                            {
                                return false;
                            }
                        }
                        2 if item.tag != "crash"
                            && !(item.tag == "issue"
                                && item.title.to_lowercase().contains("crash")) =>
                        {
                            return false;
                        }
                        3 if item.tag != "author" => return false,
                        _ => {}
                    }
                }
                (self.news.tab == 0 || self.news.tab == item.group)
                    && (!only || if model.is_empty(){!item.gpu.is_empty()}else{item.gpu.trim_start_matches("↳ ") == model})
                    && (query.is_empty()
                        || format!(
                            "{} {} {} {} {} {} {}",
                            item.title,
                            item.body,
                            item.by,
                            item.gpu,
                            item.url,
                            self.news_title(item),
                            self.news_note(item)
                        )
                        .to_lowercase()
                        .contains(&query))
            })
            .map(|(i, _)| i)
            .collect();
        if self.news.tab == 0 && query.is_empty() && topic == 0 {
            // Lead with one entry per category, then show the rest in date order.
            let mut first = vec![];
            for group in [1, 3, 4, 2] {
                if let Some(idx) = rows
                    .iter()
                    .position(|&i| self.news.data.items[i].group == group)
                {
                    first.push(rows.remove(idx));
                }
            }
            first.extend(rows);
            rows = first;
        }
        if !rows
            .iter()
            .any(|&i| self.news.data.items[i].url == self.news.selected)
        {
            self.news.selected = rows
                .first()
                .map(|&i| self.news.data.items[i].url.clone())
                .unwrap_or_default();
        }
        let heading = if reports {
            format!("{}", rows.len())
        } else if topic != 0 {
            format!("←   {}   /   #{topic}", self.tr("Volver", "Voltar", "Back"))
        } else {
            format!(
                "{}   ·   {}",
                names[self.news.tab].to_uppercase(),
                rows.len()
            )
        };
        let label = txt(
            ui.painter(),
            if reports {
                list.right_top() + vec2(-27., 9.)
            } else {
                list.left_top() + vec2(1., 10.)
            },
            &heading,
            face("head", 12.),
            if topic != 0 { CORAL } else { c::SUB },
        );
        if topic != 0 && hit(ui, label.expand(5.), "back").clicked() {
            self.news.reset();
            ui.ctx().request_repaint();
        }
        if rows.is_empty() {
            let msg = if busy {
                state
            } else if self.news.data.items.is_empty() {
                self.tr(
                    "Sin datos. Prueba a actualizar la lista.",
                    "Sem dados. Tente atualizar a lista.",
                    "No data. Try refreshing the feed.",
                )
            } else {
                self.tr(
                    "No hay resultados para estos filtros.",
                    "Nenhum resultado para estes filtros.",
                    "No matches for these filters.",
                )
            };
            center(
                ui.painter(),
                pos2(r.center().x, top + height / 2.),
                msg,
                face("head", 17.),
                c::SUB,
            );
            return;
        }
        let lr = area(list.left(), list.top() + 26., list.width(), height - 26.);
        ui.scope_builder(egui::UiBuilder::new().max_rect(lr), |ui| {
            ui.set_clip_rect(lr);
            egui::ScrollArea::vertical()
                .id_salt(("feed", self.news.rev))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(lr.width() - 9.);
                    for &idx in &rows {
                        let rr = slot(ui, if short { 66. } else { 75. });
                        if !ui.is_rect_visible(rr) {
                            continue;
                        }
                        let item = &self.news.data.items[idx];
                        let res = hit(ui, rr, ("row", idx));
                        let active = item.url == self.news.selected;
                        let a = tint(item.group);
                        let p = ui.painter();
                        p.rect_filled(
                            rr,
                            10.,
                            if active {
                                c::FIELD
                            } else if res.hovered() {
                                c::FIELD_HOVER
                            } else {
                                c::CARD
                            },
                        );
                        if active {
                            p.rect_stroke(rr, 10., Stroke::new(1.3, a), StrokeKind::Inside);
                        }
                        let x = rr.left() + 52.;
                        let cy = rr.center().y;
                        let ico = rr.left_center() + vec2(26., 0.);
                        p.rect_filled(
                            Rect::from_center_size(ico, vec2(33., 33.)),
                            9.,
                            a.gamma_multiply(0.13),
                        );
                        center(p, ico, group_icon(item.group), icon(13.), a);
                        let tag = txt(
                            p,
                            pos2(x, cy - 12.),
                            self.news_tag(item),
                            face("head", 12.),
                            a,
                        );
                        let date = date_short(&item.stamp);
                        let dt = p.text(
                            pos2(rr.right() - 14., cy - 12.),
                            Align2::RIGHT_CENTER,
                            date,
                            desc(),
                            c::SUB,
                        );
                        let author = if item.group == 3 {
                            format!(
                                "{} commit{}",
                                item.count,
                                if item.count == 1 { "" } else { "s" }
                            )
                        } else {
                            format!("@{}", item.by)
                        };
                        label_cut(
                            p,
                            area(
                                tag.right() + 9.,
                                cy - 22.,
                                (dt.left() - tag.right() - 17.).max(20.),
                                20.,
                            ),
                            &author,
                            desc(),
                            c::SUB,
                        );
                        label_cut(
                            p,
                            area(x, cy, rr.right() - x - 15., 25.),
                            &self.news_title(item),
                            face("semibold", 15.5),
                            c::TEXT,
                        );
                        if res.clicked() {
                            self.news.selected = item.url.clone();
                            ui.ctx().request_repaint();
                        }
                    }
                });
        });
        if let Some(item) = self
            .news
            .data
            .items
            .iter()
            .find(|i| i.url == self.news.selected)
        {
            let mut open_topic = None;
            let p = ui.painter();
            panel(p, detail, c::SUB, false, false);
            let inside = detail.shrink2(vec2(21., 15.));
            let a = tint(item.group);
            let link = area(inside.left(), inside.bottom() - 36., inside.width(), 36.);
            let discussion = item.group == 4
                && topic == 0
                && self
                    .news
                    .data
                    .items
                    .iter()
                    .filter(|r| r.group == 4 && r.count == item.count)
                    .count()
                    > 1;
            let related = if item
                .url
                .ends_with("226bcf289bed221008e3c565faf115011b504a25")
            {
                "https://github.com/gabztoo/LumeGX-RDNA1/pull/25#issuecomment-7649824785"
            } else {
                &item.related
            };
            let extra = discussion || feed::safe(related);
            let primary = if item.group == 3 {
                self.tr("Comparar código", "Comparar código", "Compare code")
            } else {
                self.tr("Ver en GitHub", "Ver no GitHub", "View on GitHub")
            };
            source_button(
                ui,
                if extra { cell(link, 0, 2) } else { link },
                primary,
                &item.url,
                true,
            );
            if discussion {
                let b = cell(link, 1, 2);
                let res = hit(ui, b, "thread");
                panel(p, b, a, false, res.hovered());
                center(
                    p,
                    b.center(),
                    &format!(
                        "{} #{}",
                        self.tr("Ver hilo", "Conversa", "Thread"),
                        item.count
                    ),
                    face("head", 13.),
                    c::WHITE,
                );
                if res.clicked() {
                    open_topic = Some(item.count);
                }
            } else if extra {
                let alt = if related.contains("/tree/") {
                    self.tr("Ver rama", "Ver ramo", "View branch")
                } else {
                    self.tr("Ver hilo", "Conversa", "Thread")
                };
                source_button(ui, cell(link, 1, 2), alt, related, false);
            }
            let bodyrect = area(
                inside.left(),
                inside.top(),
                inside.width(),
                inside.height() - 48.,
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(bodyrect), |ui| {
                ui.set_clip_rect(bodyrect);
                egui::ScrollArea::vertical()
                    .id_salt(("reader", &item.url))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(bodyrect.width() - 10.);
                        let tag = if item.group == 3 {
                            format!("FORK    /    {} COMMIT{}", item.count,if item.count==1{""}else{"S"})
                        } else {
                            self.news_tag(item).to_uppercase()
                        };
                        ui.label(
                            RichText::new(format!("{tag}    ·    {}", date_short(&item.stamp)))
                                .font(face("head", 12.))
                                .color(a),
                        );
                        ui.add_space(2.);
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.news_title(item))
                                    .font(face("head", if short { 19. } else { 22. }))
                                    .color(c::WHITE),
                            )
                            .wrap(),
                        );
                        let gpu = if item.gpu.is_empty() {
                            String::new()
                        } else if let Some(hw) = item.gpu.strip_prefix("↳ ") {
                            format!(
                                "    ·    {} {hw}",
                                self.tr("Hilo sobre", "Conversa sobre", "Thread about")
                            )
                        } else {
                            format!("    ·    {}", item.gpu)
                        };
                        ui.label(
                            RichText::new(format!("@{}{}", item.by, gpu))
                                .font(face("semibold", 13.))
                                .color(c::SUB),
                        );
                        ui.add_space(5.);
                        ui.separator();
                        ui.add_space(4.);
                        if item.group==3 {
                            ui.small(self.tr("Solo consulta · Sin paquete verificado","Só consulta · Sem pacote verificado","Read only · No verified package"));
                        }
                        let note = self.news_note(item);
                        if !note.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(note)
                                        .font(face("semibold", 15.))
                                        .color(c::TEXT),
                                )
                                .wrap(),
                            );
                            ui.add_space(8.);
                        }
                        if item.url.ends_with("b64996a9ac47fe3311b04f45bcfd2f3ba99e22d0") {
                                let link=self.tr("Resultados publicados por SonicRaT","Resultados publicados por SonicRaT","Results posted by SonicRaT");
                                if ui.link(RichText::new(link).color(a)).clicked(){paths::open("https://github.com/gabztoo/LumeGX-RDNA1/issues/28#issuecomment-7655574661");}
                                ui.add_space(5.);
                            }
                            if item.tag=="crash" {ui.add(egui::Label::new(RichText::new(&item.title).font(desc()).color(c::SUB)).wrap()); ui.add_space(6.);}
                        if !item.body.is_empty() {
                            let subtitle = match item.group {
                                3 => self.tr(
                                    "Cambios recientes",
                                    "Mudanças recentes",
                                    "Recent changes",
                                ),
                                4 => self.tr(
                                    "Testimonio original",
                                    "Relato original",
                                    "Original report",
                                ),
                                _ => self.tr("Texto original", "Texto original", "Original text"),
                            };
                            ui.label(
                                RichText::new(subtitle.to_uppercase())
                                    .font(face("head", 11.5))
                                    .color(a),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&item.body)
                                        .font(body())
                                        .color(if note.is_empty() { c::TEXT } else { c::SUB }),
                                )
                                .wrap(),
                            );
                        }
                    });
            });
            if let Some(n) = open_topic {
                self.news.topic = n;
                self.news.rev += 1;
                ui.ctx().request_repaint();
            }
        }
    }
}
