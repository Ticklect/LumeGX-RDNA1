// The news feed is advisory. Only the pinned revision can enter the local installer.
impl App {
    fn lab_title(&self) -> &'static str {
        self.tr("Laboratorio", "Laboratório", "Lab")
    }
    fn lab_home(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let dir = lab::home(&self.root);
        let installed = dir.join("revision").is_file();
        let valid = lab::compatible(&self.root);
        // The package comes from dgm21's release, pinned by its SHA-256.
        let online = !self.root.dir.join(lab::PACK).is_file();
        let idle = self.task.is_none() && !self.game_was_running && self.share_rx.is_none();
        let progress = matches!(self.task.as_ref().map(|t| &t.work), Some(Work::Lab { .. }));
        let head = self
            .news
            .data
            .items
            .iter()
            .find(|x| {
                x.group == 3 && x.by.eq_ignore_ascii_case("SonicRaT") && x.title == "rat-speed"
            })
            .and_then(|row| {
                row.related
                    .strip_prefix("https://github.com/SonicRaT/LumeGX-RDNA1/tree/")
            })
            .filter(|v| v.len() == 40 && v.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_owned);
        let lang = self.lang;
        let tr = |a: &'static str, b: &'static str, c: &'static str| match lang {
            Lang::Es => a,
            Lang::Pt => b,
            Lang::En => c,
        };
        let mut action = None;
        let mut transfer = None;
        let mut go = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect),|ui|{
            ui.set_clip_rect(rect);
            egui::ScrollArea::vertical().id_salt("lab-scroll").auto_shrink([false,false]).show(ui,|ui|{
                ui.set_width(rect.width()-12.);
                let purple=Color32::from_rgb(196,145,255);
                let card=|accent|egui::Frame::new().inner_margin(17).corner_radius(12.).fill(c::CARD).stroke(Stroke::new(1.,accent));
                card(purple.gamma_multiply(0.6)).show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y=3.;
                    ui.horizontal(|ui|{
                        ui.label(RichText::new("EXPERIMENTAL").font(face("head",12.)).color(purple));
                        ui.label(RichText::new("   /   RDNA 1    ·    RX 5700 XT    ·    2d0f590").font(strong()).color(c::SUB));
                        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                            let (label,col)=if !valid {(tr("Revisa la instalación","Verifique a instalação","Check installation"),GOLD)}
                            else if installed {(tr("Copia instalada","Cópia instalada","Copy installed"),c::GOOD)}
                            else {(tr("Base compatible","Base compatível","Compatible base"),c::GOOD)};
                            ui.label(RichText::new(label).color(col).font(strong()));
                        });
                    });
                    ui.add_space(4.);
                    ui.horizontal(|ui|{
                        ui.label(RichText::new("SonicRaT").font(head_font(24.)).color(c::WHITE));
                        ui.label(RichText::new("/  rat-speed").font(head_font(19.)).color(purple));

                    ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                        ui.add_enabled_ui(idle && valid,|ui|{
                            let caption=if installed{tr("Jugar con SonicRaT","Jogar com SonicRaT","Play with SonicRaT")}else{tr("Instalar mejora","Instalar melhoria","Install experiment")};
                            if button(ui,caption,true,174.,36.).clicked(){
                                action=Some(if installed{Then::LabPlay}else{Then::LabInstall { mods:self.news.lab_mods,online }});
                            }
                        });
                        if button(ui,tr("Volver al oficial","Voltar ao oficial","Back to official"),false,145.,36.).clicked(){go=Some(6)}
                        if installed && ui.link(tr("Abrir carpeta","Abrir pasta","Open folder")).clicked(){paths::open(&dir.display().to_string())}
                    });
                    });
                    ui.add_space(3.);
                    ui.label(RichText::new(tr(
                        "Iluminación sin RT, nuevos cálculos de sombras y exposición, y optimizaciones de mallas. La iluminación puede cambiar. La primera carga recompila shaders.",
                        "Iluminação sem RT, novos cálculos de sombras e exposição e otimizações de malhas. A iluminação pode mudar. A primeira carga recompila shaders.",
                        "Lighting without RT, revised shadows and exposure, and mesh optimizations. Lighting may change. The first launch recompiles shaders."
                    )).font(body()).color(c::TEXT));
                    ui.add_space(3.);
                    ui.horizontal_wrapped(|ui|{
                        if ui.link(tr("Ver cambios","Ver mudanças","View changes")).clicked(){
                            paths::open(&format!("https://github.com/SonicRaT/LumeGX-RDNA1/blob/{}/CHANGELOG.md",lab::REV))
                        }
                        ui.separator();
                        if ui.link(tr("Pruebas del autor","Testes do autor","Author’s tests")).clicked(){
                            paths::open("https://github.com/gabztoo/LumeGX-RDNA1/issues/28#issuecomment-7655574661")
                        }
                        ui.separator();
                        if ui.link(tr("Experiencias","Experiências","Reports")).clicked(){go=Some(4)}
                        ui.separator();
                        if ui.link(tr("Explorar forks","Explorar forks","Explore forks")).clicked(){go=Some(3)}
                    });
                    if let Some(head)=head && head!=lab::REV {
                        ui.colored_label(GOLD,format!("{} · {}",tr("Otra revisión en GitHub. Este paquete sigue en 2d0f590","Outra revisão no GitHub. Este pacote continua em 2d0f590","Different revision on GitHub. This package stays on 2d0f590"),&head[..7]));
                    }
                    ui.add_space(7.);
                    ui.separator();
                    ui.add_space(6.);
                    if !valid {
                        ui.colored_label(GOLD,tr("Requiere LumeGX 1.0.7 o 1.0.8 Beta 1/2 con D3D12, FSR y las DLL de Visual C++.","Exige LumeGX 1.0.7 ou 1.0.8 Beta 1/2 com D3D12, FSR e as DLLs do Visual C++.","Requires LumeGX 1.0.7 or 1.0.8 Beta 1/2 with D3D12, FSR and Visual C++ DLLs."));
                    } else if self.game_was_running {
                        ui.colored_label(GOLD,self.t("m_close_game"));
                    } else if progress {
                        ui.horizontal(|ui|{ui.spinner(); ui.label(tr("Seleccionando o verificando el ZIP…","Selecionando ou verificando o ZIP…","Selecting or verifying ZIP…"));});
                    } else if !installed {
                        ui.label(RichText::new(tr("Se copiarán tu partida y los controles una sola vez. El progreso de la prueba queda separado.","O jogo salvo e os controles serão copiados uma vez. O progresso do teste fica separado.","Your saves and controls are copied once. Trial progress stays separate.")).font(body()));
                        ui.checkbox(&mut self.news.lab_mods,tr("Copiar también mis mods locales","Copiar também meus mods locais","Also copy my local mods"));
                    } else {
                        ui.label(tr("Esta prueba usa sus propias partidas y caché. Los ajustes manuales extra se omiten. DLSS pasa a FSR.","Este teste usa seus próprios jogos salvos e cache. Variáveis extras são ignoradas. DLSS passa para FSR.","This trial uses its own saves and cache. Extra variables are ignored. DLSS falls back to FSR."));
                        ui.add_space(6.);
                        ui.add_enabled_ui(idle,|ui|{
                            ui.horizontal_wrapped(|ui|{
                                if button(ui,tr("Transferir progreso al port oficial","Transferir progresso para o port oficial","Transfer progress to official port"),false,234.,32.).clicked(){transfer=Some(false);}
                                let folder=lab::progress::backups(&self.root);
                                if folder.is_dir() {
                                    if button(ui,tr("Restaurar última copia","Restaurar último backup","Restore latest backup"),false,166.,32.).clicked(){transfer=Some(true);}
                                    if ui.link(tr("Ver copias","Ver backups","Show backups")).clicked(){paths::open(&folder.display().to_string())}
                                } else {
                                    ui.colored_label(c::SUB,tr("Con confirmación y copia de seguridad","Com confirmação e backup","With confirmation and backup"));
                                }
                            });
                        });
                    }
                });
                ui.add_space(10.);
                card(c::CARD_LINE).show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(tr("Paquete independiente","Pacote separado","Separate package")).font(strong()).color(c::WHITE));
                    ui.label(RichText::new(lab::PACK).font(body()).color(purple));
                    if online && !installed {ui.label(tr("Descarga disponible desde GitHub al confirmar.","Download disponível pelo GitHub após confirmar.","Download from GitHub is available on confirmation."));}
                    ui.label(RichText::new(tr("Pon el ZIP junto a Vista o selecciónalo al instalar. Se comprueba su SHA-256. Jugar desde Inicio siempre usa el port original. Otros forks son solo de consulta.","Coloque o ZIP ao lado do Vista ou selecione-o ao instalar. O SHA-256 será verificado. Jogar pela tela inicial sempre usa o port original. Outros forks são apenas para consulta.","Place the ZIP next to Vista or select it when installing. Its SHA-256 is checked. Home always plays the original port. Other forks are for browsing only.")).font(body()).color(c::SUB));
                    ui.collapsing(tr("Resultados del autor","Resultados do autor","Author results"),|ui|{
                        ui.label(tr("SonicRaT indica un ahorro de unos 4,7 ms en sombras e iluminación en la prisión a 1440p. Es una medición de esa escena. El rendimiento total puede variar.","SonicRaT relata uma economia de cerca de 4,7 ms nas sombras e na iluminação na prisão a 1440p. O desempenho total pode variar.","SonicRaT reports about 4.7 ms saved on shadows and lighting in the prison scene at 1440p. Overall performance can vary."));
                    });
                    ui.collapsing("SHA-256",|ui|{ui.monospace(lab::HASH);});
                });
            });
        });
        if let Some(restore) = transfer {
            self.review_progress(restore);
        }
        if let Some(to) = go {
            if to == 6 {
                self.page = 6;
            } else {
                self.news.tab = to;
                self.news.kind = 0;
                self.news.my_gpu = false;
                self.news.query.clear();
                self.news.reset();
            }
        }
        if let Some(next) = action {
            let msg = match next {
                Then::LabPlay => tr(
                    "¿Jugar con la partida de SonicRaT? Se guarda por separado. Cuando cierres el juego podrás transferir tu progreso al port oficial desde el Laboratorio.",
                    "Jogar com o save do SonicRaT? O progresso fica separado. Após fechar o jogo, você poderá transferi-lo para o port oficial pelo Laboratório.",
                    "Play with the SonicRaT save? Progress stays separate. After closing the game you can transfer your progress to the official port from the Lab.",
                ),
                _ => tr(
                    "¿Instalar SonicRaT 2d0f590 en Vista-Lab? Es código experimental de terceros y se ejecutará con tus permisos solo cuando lo inicies. El port original se conserva.",
                    "Instalar SonicRaT 2d0f590 em Vista-Lab? É código experimental de terceiros e só será executado com suas permissões quando você iniciar. O port original será mantido.",
                    "Install SonicRaT 2d0f590 in Vista-Lab? This experimental third-party code runs with your permissions only when you start it. The original port is preserved.",
                ),
            };
            let mut prompt = msg.to_owned();
            if let Then::LabInstall { mods, online } = &next {
                let source = if *online {
                    tr(
                        "Descarga desde GitHub",
                        "Download do GitHub",
                        "Download from GitHub",
                    )
                } else {
                    tr("Archivo local", "Arquivo local", "Local file")
                };
                prompt.push_str(&format!("\n\n{source} · {}", lab::PACK));
                if *mods {
                    prompt.push_str(tr(
                        "\nSe copiarán y cargarán tus mods locales.",
                        "\nSeus mods locais serão copiados e carregados.",
                        "\nLocal mods will be copied and loaded.",
                    ));
                }
            }
            self.ask(prompt, Kind::Question, next);
        }
    }

    fn progress_ready(&mut self) -> bool {
        if self.task.is_some() || self.share_rx.is_some() || paths::game_running() {
            self.say(self.t("m_close_game"), Kind::Warning);
            return false;
        }
        if self.s.get("extra").split(';').any(|s| {
            s.split_once('=')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("LARP_DATA_DIR"))
        }) {
            self.say(self.tr("Revisa la ruta personalizada LARP_DATA_DIR en Avanzado antes de transferir.","Verifique o caminho personalizado LARP_DATA_DIR em Avançado antes de transferir.","Check your custom LARP_DATA_DIR under Advanced before transferring."),Kind::Warning);
            return false;
        }
        true
    }

    fn review_progress(&mut self, restore: bool) {
        if !self.progress_ready() {
            return;
        }
        let plan = match lab::progress::prepare(&self.root, restore) {
            Ok(plan) => plan,
            Err(e) => {
                let msg=self.tr("Revisa que ambas carpetas tengan partidas completas del mismo perfil. No se ha cambiado nada.","Confira se as duas pastas têm saves completos do mesmo perfil. Nada foi alterado.","Check that both folders have complete saves for the same profile. Nothing changed.");
                self.say(format!("{msg}\n\n{e}"), Kind::Warning);
                return;
            }
        };
        if plan.unchanged() {
            self.say(
                self.tr(
                    "El progreso ya coincide. No hay nada que copiar.",
                    "O progresso já é igual. Nada para copiar.",
                    "Progress already matches. Nothing to copy.",
                ),
                Kind::Info,
            );
            return;
        }
        let mut msg = if restore {
            let title=self.tr("¿Restaurar todas las partidas oficiales y los ajustes del perfil de esta copia? Se reemplazará la carpeta de guardados actual.","Restaurar todos os saves oficiais e as configurações de perfil deste backup? A pasta de saves atual será substituída.","Restore all official saves and profile settings from this backup? This replaces the entire current saves folder.");
            format!("{title}\n{}", plan.backup_name().unwrap_or_default())
        } else {
            let title=self.tr("¿Transferir el progreso de SonicRaT al port oficial? Se añadirán o reemplazarán estos datos. Los demás guardados y ajustes se conservarán.","Transferir o progresso do SonicRaT para o port oficial? Estes dados serão adicionados ou substituídos. Os demais saves e ajustes serão mantidos.","Transfer SonicRaT progress to the official port? These entries will be added or replaced. Other saves and settings will be kept.");
            let changes = plan.changes();
            let mut list = changes
                .iter()
                .take(16)
                .map(|id| plan.describe(id))
                .collect::<Vec<_>>()
                .join("   ·   ");
            if changes.len() > 16 {
                list.push_str(&format!(" … (+{})", changes.len() - 16));
            }
            format!("{title}\n\n{list}")
        };
        if !restore && plan.newer_official() {
            msg.push_str(self.tr("\n\nHay datos distintos con la misma versión o una superior en el oficial. Confirma solo si prefieres el progreso de SonicRaT.","\n\nHá dados diferentes na mesma versão ou em uma versão superior no oficial. Confirme apenas se preferir o progresso do SonicRaT.","\n\nSome official data differs at the same or a higher revision. Only confirm if you prefer the SonicRaT progress."));
        }
        msg.push_str(self.tr("\n\nVista guardará antes una copia del oficial en Vista-Lab\\Backups. SonicRaT se conservará.","\n\nO Vista fará um backup do oficial em Vista-Lab\\Backups. O SonicRaT será mantido.","\n\nVista will back up the official saves in Vista-Lab\\Backups first. SonicRaT stays unchanged."));
        self.ask(msg, Kind::Warning, Then::LabProgress(Box::new(plan)));
    }

    fn apply_progress(&mut self, plan: &lab::progress::Plan) {
        if !self.progress_ready() {
            return;
        }
        match lab::progress::apply(&self.root, plan) {
            Ok(folder) => {
                let msg = if plan.restore {
                    self.tr(
                        "Copia restaurada. La partida anterior se guardó en",
                        "Backup restaurado. O save anterior está em",
                        "Backup restored. Your previous save is in",
                    )
                } else {
                    self.tr("Progreso transferido. Juega desde Inicio para continuar en el oficial. Copia de seguridad en","Progresso transferido. Jogue pela tela inicial para continuar no oficial. Backup em","Progress transferred. Play from Home to continue in the official port. Backup saved in")
                };
                self.say(format!("{msg}\n{}", folder.display()), Kind::Info);
            }
            Err(e) => {
                let msg=self.tr("Operación cancelada. Cierra el juego y revisa las partidas y las copias antes de volver a intentarlo.","Operação cancelada. Feche o jogo e confira os saves e backups antes de tentar novamente.","Operation cancelled. Close the game and check saves and backups before retrying.");
                self.say(format!("{msg}\n\n{e}"), Kind::Error);
            }
        }
    }

    fn launch_lab(&mut self, ctx: &egui::Context) {
        if self.task.is_some() || paths::game_running() {
            self.say(self.t("m_close_game"), Kind::Warning);
            return;
        }
        if !self.ok() || !lab::compatible(&self.root) {
            self.say(self.t("m_folder"), Kind::Warning);
            return;
        }
        let result = lab::trial(&self.root, &self.s).and_then(|(layer, s)| play::start(&s, &layer));
        match result {
            Err(e) => self.say(fmt(self.t("m_failed"), &[&e.to_string()]), Kind::Error),
            Ok(_) if self.s.on("close_on_play") => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close)
            }
            Ok(game) => self.watch_game(game, ctx),
        }
    }
}

#[cfg(test)]
mod lab_interactions {
    use super::*;
    #[test]
    fn install_asks_first_and_back_uses_original() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!(
            "vista-lab-controls-{}-{}",
            std::process::id(),
            paths::stamp_now()
        ));
        std::fs::create_dir(&path)?;
        let result = (|| -> anyhow::Result<()> {
            for name in crate::lab::RUNTIME.iter().copied().chain(["larp.exe"]) {
                let p = path.join("bin").join(name);
                std::fs::create_dir_all(p.parent().unwrap())?;
                std::fs::write(p, "fixture")?;
            }
            std::fs::write(path.join("VERSION"), "1.0.8-beta.2")?;
            let mut app = App::new(Root::at(&path), Some("es".into()), Some(8));
            assert_eq!((app.page, app.news.tab), (7, 5));
            let ctx = egui::Context::default();
            fonts(&ctx);
            style(&ctx);
            let frame = |app: &mut App, events| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(area(0., 0., 900., 440.)),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        app.lab_home(ui, area(20., 146., 860., 280.));
                    },
                );
                out.textures_delta.clear();
                out
            };
            for _ in 0..3 {
                frame(&mut app, vec![]);
            }
            for label in [
                "Instalar mejora",
                "Transferir progreso al port oficial",
                "Volver al oficial",
            ] {
                let pos = frame(&mut app, vec![])
                    .shapes
                    .into_iter()
                    .find_map(|s| {
                        if let egui::Shape::Text(t) = s.shape
                            && t.galley.text() == label
                        {
                            let p = t.visual_bounding_rect().center();
                            assert!(s.clip_rect.contains(p));
                            return Some(p);
                        }
                        None
                    })
                    .unwrap();
                frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    frame(
                        &mut app,
                        vec![egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                    );
                }
                if label == "Instalar mejora" {
                    let d = app.dialogs.pop_front().unwrap();
                    assert!(matches!(
                        d.yes,
                        Then::LabInstall {
                            mods: false,
                            online: true
                        }
                    ));
                    assert!(matches!(d.no, Then::Nothing));
                    assert!(app.task.is_none() && !lab::home(&app.root).exists());
                    lab::progress::tests::populate(&app.root)?;
                    for _ in 0..3 {
                        frame(&mut app, vec![]);
                    }
                } else if label.starts_with("Transferir") {
                    let dialog = app.dialogs.pop_front().unwrap();
                    assert!(
                        matches!(dialog.yes, Then::LabProgress(_)),
                        "{}",
                        dialog.text
                    );
                    assert!(dialog.text.contains("SARC0015") && dialog.text.contains("Backups"));
                    app.run(dialog.no, &ctx);
                    assert!(!lab::progress::backups(&app.root).exists());
                    app.review_progress(false);
                    let confirmed = app.dialogs.pop_front().unwrap();
                    app.run(confirmed.yes, &ctx);
                    assert!(
                        app.dialogs
                            .pop_front()
                            .unwrap()
                            .text
                            .contains("Progreso transferido")
                    );
                    assert!(lab::progress::prepare(&app.root, false)?.unchanged());
                    app.review_progress(true);
                    let restore = app.dialogs.pop_front().unwrap();
                    assert!(matches!(restore.yes, Then::LabProgress(_)));
                    app.run(restore.yes, &ctx);
                    assert!(!lab::progress::prepare(&app.root, false)?.unchanged());
                }
            }
            assert_eq!(app.page, 6);
            assert_eq!(app.root.dir, path);
            Ok(())
        })();
        std::fs::remove_dir_all(&path)?;
        result
    }
}
