// Update center. The port and the launcher have separate release streams.
use crate::update::Catalog;
struct Lookup {
    port: Result<Catalog, String>,
    vista: Option<Result<Catalog, String>>,
}
impl Lookup {
    fn fetch(beta: bool) -> Self {
        let port = update::catalog(false, beta).map_err(|e| e.to_string());
        let vista =
            update::PUBLISHER.map(|_| update::catalog(true, false).map_err(|e| e.to_string()));
        Self { port, vista }
    }
}
#[derive(Default)]
struct Hub {
    checked: Option<std::time::Instant>,
    beta: bool,
    jump: bool,
    port: Catalog,
    vista: Catalog,
    vista_error: Option<String>,
    backup: Option<Release>,
    vista_backup: Option<Release>,
    notified: String,
}
impl Hub {
    fn check_due(&self) -> bool {
        self.checked
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(3600))
    }
    fn new(root: &Root) -> Self {
        Self {
            beta: std::fs::read_to_string(root.dir.join("LumeVista.channel"))
                .is_ok_and(|s| s.trim() == "beta"),
            backup: crate::recovery::previous(root, false),
            vista_backup: crate::recovery::previous(root, true),
            ..Default::default()
        }
    }
}
impl App {
    fn beta2_summary(&self) -> &'static str {
        self.tr("La Beta 2 reduce el trabajo de CPU al procesar mallas y actualiza el perfil de 16 GB. Si desaparecen objetos, desactiva la preparación diferida en Avanzado y reinicia el juego.","A Beta 2 reduz o trabalho da CPU nas malhas e atualiza o perfil de 16 GB. Se objetos sumirem, desative o adiamento em Avançado e reinicie o jogo.","Beta 2 reduces CPU work on mesh batches and updates the 16 GB profile. If objects disappear, turn off Defer mesh pipelines in Advanced and restart the game.")
    }
    fn updating(&self) -> bool {
        matches!(self.task.as_ref().map(|t| &t.work), Some(Work::Update(_)))
    }
    fn on_catalog(&mut self, lookup: Lookup) {
        self.hub.port = Catalog::default();
        self.check = match lookup.port {
            Ok(cat) => {
                self.hub.port = cat;
                match self.hub.port.candidate(self.hub.beta) {
                    Some(item) if item.newer(&self.root.version) => Check::New(item.clone()),
                    Some(_) => Check::Latest,
                    None => Check::Failed(
                        self.tr(
                            "Sin versiones para este canal.",
                            "Nenhuma versão neste canal.",
                            "No releases on this channel.",
                        )
                        .into(),
                    ),
                }
            }
            Err(err) => Check::Failed(err),
        };
        self.hub.vista_error = None;
        self.hub.vista = Catalog::default();
        match lookup.vista {
            Some(Ok(cat)) => self.hub.vista = cat,
            Some(Err(e)) => self.hub.vista_error = Some(e),
            None => {}
        }
        let mut releases = Vec::new();
        if let Check::New(r) = &self.check {
            releases.push(r.clone());
        }
        if let Some(r) = self
            .hub
            .vista
            .candidate(false)
            .filter(|r| r.newer(update::VISTA))
        {
            releases.push(r.clone());
        }
        let info = releases
            .iter()
            .map(|r| format!("{}:{}", r.vista, r.tag))
            .collect::<Vec<_>>()
            .join("\n");
        if !info.is_empty() && self.hub.notified != info && !self.updating() {
            self.hub.notified = info;
            let title = if releases.len() == 1 {
                self.tr(
                    "Hay una actualización disponible",
                    "Atualização disponível",
                    "Update available",
                )
            } else {
                self.tr(
                    "Hay actualizaciones disponibles",
                    "Atualizações disponíveis",
                    "Updates available",
                )
            };
            self.ask(title, Kind::Info, Then::ShowCenter(releases));
        }
    }

    // Keep each action beside its own version, even if both channels have a release.
    fn update_choices(&self, ui: &mut egui::Ui, releases: &[Release]) -> Option<Release> {
        let mut selected = None;
        for r in releases {
            let (name, old) = if r.vista {
                ("Vista", update::VISTA)
            } else {
                ("LumeGX", self.root.version.as_str())
            };
            egui::Frame::new()
                .fill(c::FIELD)
                .corner_radius(8.)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(name).font(head_font(16.)).color(c::WHITE));
                            ui.label(
                                RichText::new(format!("{old}   →   {}", r.version_text()))
                                    .font(body())
                                    .color(c::TEXT),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if r.ready {
                                ui.add_enabled_ui(
                                    self.root.packaged && self.task.is_none(),
                                    |ui| {
                                        let label = self.tr(
                                            "Actualizar ahora",
                                            "Atualizar agora",
                                            "Update now",
                                        );
                                        if button(ui, label, true, 150., 36.).clicked() {
                                            selected = Some(r.clone());
                                        }
                                    },
                                );
                            } else {
                                self.missing_package(ui);
                            }
                        });
                    });
                });
            ui.add_space(4.);
        }
        selected
    }
    fn missing_package(&self, ui: &mut egui::Ui) {
        ui.small(self.tr(
            "Falta el paquete o su SHA-256.",
            "Falta o pacote ou o SHA-256.",
            "Package or SHA-256 unavailable.",
        ));
    }
    fn confirm_release(&mut self, r: Release) {
        if self.task.is_some() || !r.ready {
            return;
        }
        let (name, old) = if r.vista {
            ("Vista", update::VISTA)
        } else {
            ("LumeGX", self.root.version.as_str())
        };
        let action = if r.restore.is_some() {
            self.tr(
                "Restaurar copia local",
                "Restaurar cópia local",
                "Restore local backup",
            )
        } else {
            self.tr(
                "Descargar y verificar con SHA-256",
                "Baixar e verificar com SHA-256",
                "Download and verify with SHA-256",
            )
        };
        let size = if r.bytes > 0 {
            format!(" · {:.1} MB", r.bytes as f64 / 1048576.)
        } else {
            String::new()
        };
        let note=self.tr("Se guardará una copia en Vista-backups antes de sustituir archivos. Vista se reiniciará. ¿Continuar?",
 "Uma cópia será salva em Vista-backups antes de substituir os arquivos. O Vista será reiniciado. Continuar?",
 "A backup will be saved in Vista-backups before replacing files. Vista will restart. Continue?");
        self.ask(
            format!(
                "{name}   {old}   →   {}\n{action}{size}\n\n{note}",
                r.version_text()
            ),
            Kind::Question,
            Then::Update(r),
        );
    }
    fn update_center(&mut self, ui: &mut egui::Ui) {
        if std::mem::take(&mut self.hub.jump) {
            ui.scroll_to_cursor(Some(Align::TOP))
        }
        let busy = matches!(self.check, Check::Checking(_)) || self.task.is_some();
        let active = !busy && self.root.packaged;
        let title = self.tr(
            "Centro de actualizaciones",
            "Central de atualizações",
            "Update center",
        );
        let h = slot(ui, 40.);
        let p = ui.painter();
        p.rect_filled(area(h.left(), h.top() + 6., 4., 26.), 2., PINK);
        txt(
            p,
            h.left_center() + vec2(13., 0.),
            &title.to_uppercase(),
            face("poster", 23.),
            c::WHITE,
        );
        let check = area(h.right() - 138., h.top() + 2., 138., 34.);
        let response = hit(ui, check, "refresh_upd");
        panel(p, check, CORAL, false, response.hovered() && active);
        center(
            p,
            check.center(),
            self.t("b_check"),
            strong(),
            if active { CORAL } else { c::DIM },
        );
        if active && response.clicked() {
            self.start_check()
        }
        let row = slot(ui, 74.);
        let available = self.hub.port.candidate(self.hub.beta);
        let latest = available
            .map(Release::version_text)
            .unwrap_or_else(|| "—".into());
        for (i, (k, value, color)) in [
            (
                self.tr("INSTALADA", "INSTALADA", "INSTALLED"),
                self.root.version.as_str(),
                c::TEXT,
            ),
            (
                self.tr("ÚLTIMA DEL CANAL", "ÚLTIMA DO CANAL", "LATEST ON CHANNEL"),
                latest.as_str(),
                if matches!(self.check, Check::New(_)) {
                    CORAL
                } else {
                    c::GOOD
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let a = cell(row, i, 2);
            let p = ui.painter();
            panel(p, a, color, false, false);
            txt(
                p,
                a.left_top() + vec2(15., 20.),
                k,
                face("head", 11.),
                c::SUB,
            );
            txt(
                p,
                a.left_bottom() + vec2(14., -23.),
                value,
                face("head", 20.),
                color,
            );
        }
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            let mut beta = self.hub.beta;
            ui.add_enabled_ui(active, |ui| {
                for (is_beta, text) in [
                    (false, self.tr("Estable", "Estável", "Stable")),
                    (
                        true,
                        self.tr("Estable + betas", "Estável + betas", "Stable + betas"),
                    ),
                ] {
                    if ui
                        .selectable_label(beta == is_beta, RichText::new(text).font(strong()))
                        .clicked()
                    {
                        beta = is_beta
                    }
                }
            });
            if beta != self.hub.beta {
                match std::fs::write(
                    self.root.dir.join("LumeVista.channel"),
                    if beta { "beta" } else { "stable" },
                ) {
                    Ok(()) => {
                        self.hub.beta = beta;
                        self.hub.port = Catalog::default();
                        self.start_check()
                    }
                    Err(e) => self.say(e.to_string(), Kind::Warning),
                }
            }
        });
        let was_enabled = self.s.on("update_check");
        let row = slot(ui, 60.);
        self.switch(
            ui,
            row,
            "update_check",
            "auto_check",
            "auto_check_note",
            "\u{e895}",
        );
        if !was_enabled && self.s.on("update_check") && !busy {
            self.start_check();
        }
        let mut selected = None;
        let status = match &self.check {
            Check::Dev => self.t("upd_dev"),
            Check::Idle => self.tr("Búsqueda manual", "Busca manual", "Manual check"),
            Check::Checking(_) => self.t("upd_checking"),
            Check::Latest if latest != self.root.version => self.tr(
                "Tu versión es más reciente. Se conservará.",
                "Sua versão é mais recente e será mantida.",
                "Your version is newer and will be kept.",
            ),
            Check::Latest => self.tr("Estás al día", "Tudo atualizado", "Up to date"),
            Check::Failed(_) => self.tr(
                "No se pudo comprobar el canal",
                "Falha ao consultar o canal",
                "Channel check failed",
            ),
            Check::New(_) => self.tr(
                "Nueva versión disponible",
                "Nova versão disponível",
                "New release available",
            ),
        };
        ui.horizontal_wrapped(|ui| {
            let col = match self.check {
                Check::New(_) => CORAL,
                Check::Failed(_) => c::WARN,
                Check::Latest => c::GOOD,
                _ => c::SUB,
            };
            if matches!(self.check, Check::Checking(_)) {
                ui.spinner();
            }
            ui.label(RichText::new(status).font(strong()).color(col));
            if let Check::New(r) = &self.check {
                self.install_button(ui, r, active, &mut selected)
            }
        });
        if let Check::Failed(e) = &self.check {
            ui.small(e);
        }
        if self.hub.port.fallback {
            ui.small(self.tr(
                "Consulta alternativa de GitHub. Las notas completas se abren en el navegador.",
                "Consulta alternativa do GitHub. Abra as notas completas no navegador.",
                "Using the public GitHub feed. Open the full notes in your browser.",
            ));
        }
        if let Some(t) = &self.task
            && matches!(t.work, Work::Update(_))
        {
            let progress = t.progress.lock().map(|s| s.clone()).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{}   {progress}",
                    self.tr("Actualizando", "Atualizando", "Updating")
                ));
            });
        }
        self.group(
            ui,
            self.tr(
                "Historial de cambios",
                "Histórico de alterações",
                "Release history",
            ),
        );
        if let Some(first) = self.hub.port.candidate(self.hub.beta) {
            self.release_notes(ui, first)
        }
        let count = self.hub.port.history.len();
        if count > 1 {
            egui::CollapsingHeader::new(format!(
                "{}  ·  {}",
                self.tr("Todas las versiones", "Todas as versões", "All releases"),
                count
            ))
            .id_salt("versions")
            .show(ui, |ui| {
                for item in &self.hub.port.history {
                    self.release_notes(ui, item);
                    ui.separator();
                }
            });
        } else if count == 0
            && ui
                .link(self.tr(
                    "Ver versiones en GitHub",
                    "Ver versões no GitHub",
                    "Releases on GitHub",
                ))
                .clicked()
        {
            paths::open(&format!("{}/releases", paths::REPO_URL))
        }
        self.pad(ui);
        self.group(ui, self.tr("Recuperación", "Recuperação", "Recovery"));
        if self.hub.backup.is_none() && self.hub.vista_backup.is_none() {
            ui.label(RichText::new(self.tr("La primera actualización creará una copia local para volver a la versión anterior.","A primeira atualização criará uma cópia local para voltar à versão anterior.","The first update will create a local backup so you can return to the previous version.")).font(desc()).color(c::SUB));
        }
        for item in [self.hub.backup.as_ref(), self.hub.vista_backup.as_ref()]
            .into_iter()
            .flatten()
        {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{}   {}",
                        if item.vista { "Vista" } else { "LumeGX" },
                        item.version_text()
                    ))
                    .font(strong()),
                );
                ui.add_enabled_ui(!busy, |ui| {
                    if button(
                        ui,
                        self.tr("Restaurar", "Restaurar", "Restore"),
                        false,
                        110.,
                        30.,
                    )
                    .clicked()
                    {
                        selected = Some(item.clone())
                    }
                });
                if ui
                    .link(self.tr("Ver copia", "Ver cópia", "Show backup"))
                    .clicked()
                    && let Some(path) = &item.restore
                {
                    paths::open(&path.display().to_string())
                }
            });
        }
        self.pad(ui);
        self.group(ui, &format!("Vista Community   /   {}", update::VISTA));
        if update::PUBLISHER.is_none() {
            ui.label(
                RichText::new(self.tr(
                    "Actualización manual de Vista. El canal del lanzador aún no está publicado.",
                    "Atualização manual do Vista. O canal do launcher ainda não foi publicado.",
                    "Update Vista manually. The launcher channel has not been published yet.",
                ))
                .font(desc())
                .color(c::SUB),
            );
        } else if let Some(err) = &self.hub.vista_error {
            ui.small(err);
        } else if let Some(r) = self.hub.vista.candidate(false) {
            self.release_notes(ui, r);
            if r.newer(update::VISTA) {
                self.install_button(ui, r, active, &mut selected)
            }
        }
        if let Some(r) = selected {
            self.confirm_release(r)
        }
        self.pad(ui);
    }
    fn install_button(
        &self,
        ui: &mut egui::Ui,
        r: &Release,
        enabled: bool,
        selected: &mut Option<Release>,
    ) {
        if r.ready {
            ui.add_enabled_ui(enabled, |ui| {
                if button(
                    ui,
                    &fmt(self.t("b_update"), &[&r.version_text()]),
                    true,
                    136.,
                    32.,
                )
                .clicked()
                {
                    *selected = Some(r.clone());
                }
            });
        } else {
            self.missing_package(ui);
        }
    }
    fn release_notes(&self, ui: &mut egui::Ui, r: &Release) {
        let ver = r.version_text();
        let lane = if r.beta() {
            "BETA"
        } else {
            self.tr("ESTABLE", "ESTÁVEL", "STABLE")
        };
        let repo = if r.vista {
            update::PUBLISHER.unwrap_or_default()
        } else {
            "gabztoo/LumeGX-RDNA1"
        };
        let url = format!("https://github.com/{repo}/releases/tag/{}", r.tag);
        let summary=match ver.as_str(){
 "3.1.0" if r.vista => self.tr("Laboratorio de la comunidad con pruebas opcionales en una carpeta separada.","Laboratório da comunidade com testes opcionais em uma pasta separada.","Community Lab with optional trials in a separate folder."),
 "3.0.4" if r.vista => self.tr("Actualiza desde el aviso, omite la introducción en Juego y pega texto con Ctrl+V.","Atualize pelo aviso, pule a introdução em Jogo e cole texto com Ctrl+V.","Update from the notification, skip the intro on the Game tab and paste text with Ctrl+V."),
 "3.0.3" if r.vista => self.tr("Distintivos para novedades y mejoras en cada pestaña.", "Destaques para novidades e melhorias em cada aba.", "Highlights for new and updated controls in each tab."),
 "3.0.2" if r.vista => self.tr("Controles de la Beta 2 y comprobación de actualizaciones cada hora.","Controles da Beta 2 e verificação de atualizações a cada hora.","Beta 2 controls and hourly update checks."),
 _ if r.vista => "",
 "1.0.8-beta.2"=>self.beta2_summary(),
 "1.0.8-beta.1"=>self.tr("Reutiliza memoria, reduce llamadas a Direct3D 12 y mejora la visibilidad en interiores.","Reutiliza memória, reduz chamadas ao Direct3D 12 e melhora a visibilidade em interiores.","Reuses memory, reduces Direct3D 12 calls and improves indoor visibility."),
 "1.0.7"=>self.tr("Corrige fallos de la GPU al activar los reflejos de los espejos en interiores.","Corrige falhas da GPU ao ativar reflexos de espelhos em interiores.","Fixes GPU crashes when activating mirror reflections indoors."),
 "1.0.6"=>self.tr("Mejora la recuperación cuando se llena la VRAM al cambiar los ajustes con F10.","Melhora a recuperação quando a VRAM fica cheia ao mudar opções no F10.","Improves recovery when F10 changes fill video memory."),
 "1.0.5"=>self.tr("Corrige cierres repetidos en interiores de la primera misión.","Corrige falhas recorrentes nos interiores da primeira missão.","Fixes recurring crashes indoors in the first mission."),
 "1.0.4"=>self.tr("Corrige los bloques oscuros sobre el agua por la noche.","Corrige blocos escuros sobre a água à noite.","Fixes dark blocks on water at night."),
 "1.0.3"=>self.tr("Adapta los iconos al mando o al teclado al iniciar.","Adapta os ícones ao controle ou teclado ao iniciar.","Selects keyboard or controller icons at startup."),
 "1.0.2"=>self.tr("Añade DLSS mediante HelixSR en Radeon RX 5000.","Adiciona DLSS via HelixSR nas Radeon RX 5000.","Adds DLSS via HelixSR on Radeon RX 5000."),
 "1.0.1"=>self.tr("Permite reasignar teclas con F10 y elegir perfiles de teclado.","Permite remapear teclas no F10 e escolher perfis de teclado.","Supports F10 key remapping and keyboard profiles."),
 "1.0.0"=>self.tr("Primera versión con lanzador nativo y controles de teclado y ratón.","Primeira versão com launcher nativo e controles de teclado e mouse.","First release with native launcher and keyboard and mouse controls."),
 _=>"",
 };
        egui::Frame::new()
            .fill(c::CARD)
            .corner_radius(10)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("v{ver}")).font(strong()));
                    ui.label(
                        RichText::new(lane)
                            .color(if r.beta() { CORAL } else { c::GOOD })
                            .font(small()),
                    );
                    ui.label(RichText::new(&r.date).font(small()).color(c::SUB));
                    if ui.link("GitHub").clicked() {
                        paths::open(&url)
                    }
                    let lang = match self.lang {
                        Lang::Es => "es",
                        Lang::Pt => "pt",
                        Lang::En => "en",
                    };
                    if ui
                        .link(self.tr("Traducir notas", "Traduzir notas", "Translate notes"))
                        .on_hover_text("Google Translate")
                        .clicked()
                    {
                        paths::open(&format!(
                            "https://translate.google.com/translate?sl=auto&tl={lang}&u={url}"
                        ));
                    }
                });
                if !summary.is_empty() {
                    ui.label(RichText::new(summary).font(desc()).color(c::SUB));
                }
                if !r.body.is_empty() {
                    let body = match self.lang {
                        Lang::En => r.body.split_once("## English").map_or(&*r.body, |(_, s)| s),
                        _ => r.body.split_once("## English").map_or(&*r.body, |(s, _)| s),
                    };
                    ui.push_id((&url, ui.next_auto_id()), |ui| {
                        egui::CollapsingHeader::new(self.tr(
                            "Notas originales",
                            "Notas originais",
                            "Original notes",
                        ))
                        .default_open(summary.is_empty())
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(155.)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(RichText::new(body.trim()).font(desc()))
                                            .wrap(),
                                    );
                                });
                        });
                    });
                }
            });
    }
}

#[cfg(test)]
mod recurring_checks {
    use super::*;
    #[test]
    fn checks_when_enabled_then_waits_an_hour() {
        let mut hub = Hub::default();
        assert!(hub.check_due());
        let now = std::time::Instant::now();
        hub.checked = Some(now);
        assert!(!hub.check_due());
        hub.checked = Some(now - std::time::Duration::from_secs(3601));
        assert!(hub.check_due());
    }
}

#[cfg(test)]
mod notification_tests {
    use super::*;

    fn notice(lang: &str, port: Option<bool>, vista: Option<bool>) -> (App, egui::Context) {
        let mut root =
            Root::at(&std::env::temp_dir().join(format!("vista-alert-{}", std::process::id())));
        root.packaged = true;
        root.version = "1.0.8-beta.2".into();
        let mut app = App::new(root, Some(lang.into()), None);
        let catalog = |ready: Option<bool>, vista| Catalog {
            history: ready
                .into_iter()
                .map(|ready| {
                    let mut r = update::from_tag(if vista { "v9.0.0" } else { "v2.0.0" }).unwrap();
                    r.vista = vista;
                    r.ready = ready;
                    r
                })
                .collect(),
            fallback: false,
        };
        app.on_catalog(Lookup {
            port: Ok(catalog(port, false)),
            vista: Some(Ok(catalog(vista, true))),
        });
        let ctx = egui::Context::default();
        fonts(&ctx);
        style(&ctx);
        (app, ctx)
    }

    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(area(0., 0., 900., 560.)),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |_| {
            if let Some(action) = app.show_dialog(ctx) {
                assert!(!matches!(action, Then::Update(_)), "must confirm first");
                app.run(action, ctx);
            }
        });
        out.textures_delta.clear();
        out
    }

    fn positions(app: &mut App, ctx: &egui::Context, label: &str) -> Vec<Pos2> {
        for _ in 0..3 {
            frame(app, ctx, vec![]);
        }
        frame(app, ctx, vec![])
            .shapes
            .into_iter()
            .filter_map(|s| {
                if let egui::Shape::Text(t) = s.shape
                    && t.galley.text() == label
                {
                    let pos = t.visual_bounding_rect().center();
                    assert!(s.clip_rect.contains(pos));
                    return Some(pos);
                }
                None
            })
            .collect()
    }

    fn click(app: &mut App, ctx: &egui::Context, pos: Pos2) {
        frame(app, ctx, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                app,
                ctx,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }

    #[test]
    fn click_targets_only_the_selected_package_and_asks_first() {
        for (lang, label, port, vista, index, launcher) in [
            ("es", "Actualizar ahora", Some(true), None, 0, false),
            ("pt", "Atualizar agora", None, Some(true), 0, true),
            ("en", "Update now", Some(true), Some(true), 1, true),
            ("es", "Actualizar ahora", Some(true), Some(true), 0, false),
            ("es", "Actualizar ahora", Some(false), Some(true), 0, true),
        ] {
            let (mut app, ctx) = notice(lang, port, vista);
            let targets = positions(&mut app, &ctx, label);
            assert_eq!(
                targets.len(),
                usize::from(port == Some(true)) + usize::from(vista == Some(true))
            );
            click(&mut app, &ctx, targets[index]);
            assert!(
                matches!(&app.dialogs.front().unwrap().yes, Then::Update(r) if r.vista == launcher && r.ready)
            );
            assert!(app.task.is_none());
        }
    }

    #[test]
    fn unavailable_package_keeps_details_and_later() {
        for (label, page) in [("Más tarde", 6), ("Ver cambios", 5)] {
            let (mut app, ctx) = notice("es", Some(false), None);
            assert!(positions(&mut app, &ctx, "Actualizar ahora").is_empty());
            let pos = positions(&mut app, &ctx, label)[0];
            click(&mut app, &ctx, pos);
            assert!(app.dialogs.is_empty() && app.task.is_none());
            assert_eq!(app.page, page);
        }
    }
}
