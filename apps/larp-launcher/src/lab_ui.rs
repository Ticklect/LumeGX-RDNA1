// The Lab, retired (see lab.rs). What is left of it: a card on Community, only where a Lab save
// is, to bring that progress into the official saves or restore the backup made first.
impl App {
    fn lab_title(&self) -> &'static str {
        self.tr("Partida del Lab", "Save do Lab", "Lab save")
    }
    fn lab_home(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let dir = lab::home(&self.root);
        let save = dir.join("revision").is_file();
        let backups = lab::progress::backups(&self.root);
        let idle = self.task.is_none() && !self.game_was_running && self.share_rx.is_none();
        let lang = self.lang;
        let tr = |a: &'static str, b: &'static str, c: &'static str| match lang {
            Lang::Es => a,
            Lang::Pt => b,
            Lang::En => c,
            _ => crate::texts::inline(lang, c),
        };
        let mut transfer = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect),|ui|{
            ui.set_clip_rect(rect);
            egui::Frame::new().inner_margin(17).corner_radius(12.).fill(c::CARD).stroke(Stroke::new(1.,c::CARD_LINE)).show(ui,|ui|{
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y=6.;
                ui.label(RichText::new(tr("LABORATORIO · RETIRADO","LABORATÓRIO · ENCERRADO","LAB · RETIRED")).font(face("head",12.)).color(CORAL));
                ui.label(RichText::new(tr(
                    "El Laboratorio ya no instala ni inicia la versión experimental de SonicRaT: era una versión fija (2d0f590) para LumeGX 1.0.7 y 1.0.8 que ya no se mantiene. Tu partida del Laboratorio sigue en su carpeta y puedes pasarla al juego oficial.",
                    "O Laboratório não instala nem inicia mais a versão experimental do SonicRaT: era uma versão fixa (2d0f590) para o LumeGX 1.0.7 e 1.0.8 que não é mais mantida. Seu save do Laboratório continua na pasta dele e você pode passá-lo para o jogo oficial.",
                    "The Lab no longer installs or starts SonicRaT's experimental build: it was a fixed build (2d0f590) for LumeGX 1.0.7 and 1.0.8 that is no longer maintained. Your Lab save is still in its folder, and you can bring it into the official game."
                )).font(body()).color(c::TEXT));
                ui.add_space(4.);
                if self.game_was_running {
                    ui.colored_label(GOLD,self.t("m_close_game"));
                }
                ui.add_enabled_ui(idle,|ui|{
                    ui.horizontal_wrapped(|ui|{
                        if save && button(ui,tr("Transferir progreso al port oficial","Transferir progresso para o port oficial","Transfer progress to official port"),false,234.,32.).clicked(){transfer=Some(false);}
                        if backups.is_dir() {
                            if button(ui,tr("Restaurar última copia","Restaurar último backup","Restore latest backup"),false,166.,32.).clicked(){transfer=Some(true);}
                            if ui.link(tr("Ver copias","Ver backups","Show backups")).clicked(){paths::open(&backups.display().to_string())}
                        } else {
                            ui.colored_label(c::SUB,tr("Con confirmación y copia de seguridad","Com confirmação e backup","With confirmation and backup"));
                        }
                        if save && ui.link(tr("Abrir carpeta","Abrir pasta","Open folder")).clicked(){paths::open(&dir.display().to_string())}
                    });
                });
            });
        });
        if let Some(restore) = transfer {
            self.review_progress(restore);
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
}

#[cfg(test)]
mod lab_interactions {
    use super::*;
    #[test]
    fn only_a_lab_save_shows_the_lab_and_it_can_only_be_brought_home() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!(
            "vista-lab-retired-{}-{}",
            std::process::id(),
            paths::stamp_now()
        ));
        std::fs::create_dir_all(path.join("bin"))?;
        let result = (|| -> anyhow::Result<()> {
            std::fs::write(path.join("bin").join("larp.exe"), "fixture")?;
            std::fs::write(path.join("VERSION"), "1.0.9")?;
            // No Lab here: nothing of it is shown, and its old page number falls back to Overview.
            assert!(!lab::left(&Root::at(&path)));
            lab::progress::tests::populate(&Root::at(&path))?;
            assert!(lab::left(&Root::at(&path)));
            let mut app = App::new(Root::at(&path), Some("es".into()), Some(8));
            assert_eq!((app.page, app.news.tab), (7, 0));
            app.news.tab = 5;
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
            let texts: Vec<String> = frame(&mut app, vec![])
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            assert!(!texts.iter().any(|t| t.contains("Instalar") || t.contains("Jugar con SonicRaT")), "{texts:?}");
            let label = "Transferir progreso al port oficial";
            let pos = frame(&mut app, vec![])
                .shapes
                .into_iter()
                .find_map(|s| match s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect().center()),
                    _ => None,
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
            let dialog = app.dialogs.pop_front().unwrap();
            assert!(matches!(dialog.yes, Then::LabProgress(_)), "{}", dialog.text);
            assert!(dialog.text.contains("SARC0015") && dialog.text.contains("Backups"));
            app.run(dialog.no, &ctx);
            assert!(!lab::progress::backups(&app.root).exists());
            app.review_progress(false);
            let confirmed = app.dialogs.pop_front().unwrap();
            app.run(confirmed.yes, &ctx);
            assert!(app.dialogs.pop_front().unwrap().text.contains("Progreso transferido"));
            assert!(lab::progress::prepare(&app.root, false)?.unchanged());
            app.review_progress(true);
            let restore = app.dialogs.pop_front().unwrap();
            assert!(matches!(restore.yes, Then::LabProgress(_)));
            app.run(restore.yes, &ctx);
            assert!(!lab::progress::prepare(&app.root, false)?.unchanged());
            Ok(())
        })();
        std::fs::remove_dir_all(&path)?;
        result
    }
}
