// The Achievements page: what the game unlocked here (crates/larp-achievements), and the game in
// the player's Steam library (steam.rs, steam_page.rs).

use crate::steam::{self, Steam};
use larp_achievements::{Achievement, LIST, Progress as Earned, art};

/// The page's number (8 was the Lab's, which leads to Community).
const TROPHIES: usize = 9;

/// The popup's places as the small screen has them: three across the top, three across the foot.
const PLACES: [&str; 6] = ["top-left", "top", "top-right", "bottom-left", "bottom", "bottom-right"];

/// The middle of the popup's plate on a screen `r`, as the game puts it (larp-gpu's
/// `popup_corner`), and the plate's size.
fn popup_plate(r: Rect, place: &str, size: &str) -> Rect {
    let k = r.height() / 1080.;
    let big = match size {
        "small" => 0.64,
        "large" => 1.0,
        _ => 0.77,
    };
    let (w, h) = (520. * k * big, 96. * k * big);
    let x = match place {
        "top-left" | "bottom-left" => r.left() + 48. * k,
        "top-right" | "bottom-right" => r.right() - 48. * k - w,
        _ => r.center().x - w / 2.,
    };
    let y = match place {
        "top" | "top-left" | "top-right" => r.top() + 110. * k,
        "bottom-left" => r.bottom() - 220. * k - h,
        _ => r.bottom() - 134. * k - h,
    };
    area(x, y, w, h)
}

/// A small screen of the game with the popup in its place; the place clicked, if one was.
fn popup_screen(ui: &egui::Ui, r: Rect, place: &str, size: &str) -> Option<usize> {
    let p = ui.painter().with_clip_rect(r);
    let k = r.height() / 1080.;
    // An evening sky, the sea, and the title's own things as faint shapes.
    let mut sky = egui::Mesh::default();
    let tones = [(0., (0x2B, 0x2C, 0x66)), (0.42, (0x8A, 0x3F, 0x8E)), (0.64, (0xE0, 0x6A, 0x7E)), (0.66, (0x3A, 0x22, 0x55)), (1., (0x17, 0x0E, 0x2B))];
    for (i, (y, (red, green, blue))) in tones.into_iter().enumerate() {
        let tone = Color32::from_rgb(red, green, blue);
        sky.colored_vertex(pos2(r.left(), r.top() + r.height() * y), tone);
        sky.colored_vertex(pos2(r.right(), r.top() + r.height() * y), tone);
        if i > 0 {
            let n = i as u32 * 2;
            sky.add_triangle(n - 2, n - 1, n);
            sky.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(sky);
    let faint = Color32::from_white_alpha(70);
    p.rect_filled(Rect::from_min_max(r.min + vec2(32., 884.) * k, r.min + vec2(334., 1052.) * k), 2., faint);
    p.hline(r.left() + 680. * k..=r.left() + 1240. * k, r.top() + 40. * k, Stroke::new(1., faint));

    let mut asked = None;
    for (i, name) in PLACES.into_iter().enumerate() {
        let part = vec2(r.width() / 3., r.height() / 2.);
        let spot = Rect::from_min_size(r.min + vec2((i % 3) as f32 * part.x, (i / 3) as f32 * part.y), part);
        let res = hit(ui, spot, ("popup-spot", i));
        let h = ease_hover(&res);
        if name != place && h > 0. {
            let plate = popup_plate(r, name, size);
            p.rect_filled(plate, 1., Color32::from_white_alpha((46. * h) as u8));
            p.rect_stroke(plate, 1., Stroke::new(1., Color32::from_white_alpha((150. * h) as u8)), StrokeKind::Inside);
        }
        if res.clicked() {
            asked = Some(i);
        }
    }
    // It glides to a place newly chosen.
    let to = popup_plate(r, place, size);
    let glide = |name: &str, v: f32| p.ctx().animate_value_with_time(egui::Id::unique(("popup-plate", name)), v, 0.22);
    let (x, y, w, h) = (glide("x", to.left() - r.left()), glide("y", to.top() - r.top()), glide("w", to.width()), glide("h", to.height()));
    let plate = area(r.left() + x, r.top() + y, w, h);
    p.rect_filled(plate, 0., Color32::from_rgb(0x1E, 0x0D, 0x36));
    p.rect_filled(area(plate.left(), plate.top(), h, h), 0., Color32::from_rgb(0xF6, 0x48, 0xAC));
    p.hline(plate.left() + h..=plate.right(), plate.bottom() - 0.5, Stroke::new(1., CORAL));
    p.hline(plate.left() + h * 1.4..=plate.left() + w * 0.72, plate.center().y, Stroke::new(1.5, Color32::from_white_alpha(220)));
    ui.painter().rect_stroke(r, 3., Stroke::new(1., c::FIELD_LINE), StrokeKind::Outside);
    asked
}

/// Where the game stands in Steam.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InSteam {
    #[default]
    Unknown,
    /// No Steam on this PC, or nobody has logged in to it.
    None,
    /// Not in the library.
    Out,
    /// In it; `page`: Steam is open so that the achievements show on the game's page.
    In { page: bool },
}

/// What the Steam buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamWork {
    Add,
    Remove,
    /// Steam started so that the game's page has the achievements.
    Open,
}

/// How a Steam button's work went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamDone {
    Done,
    /// The store's pictures could not be fetched: the ones there stay.
    NoPictures,
    /// All of it was as it should be: Steam was left open.
    UpToDate,
}

/// How often the page looks at the achievements' file and at Steam: as often as Steam's page is seen to.
const TROPHIES_LOOK: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
struct Trophies {
    progress: Earned,
    /// The file read and its time, and when it was last looked at.
    read: Option<(PathBuf, std::time::SystemTime)>,
    looked: Option<std::time::Instant>,
    /// 0 every one, 1 the unlocked, 2 the others.
    filter: usize,
    /// Secret ones the player asked to see.
    told: std::collections::BTreeSet<u32>,
    /// The pictures drawn so far, by number and whether in colour, and their side in pixels.
    pictures: std::collections::HashMap<(u32, bool), egui::TextureHandle>,
    pictures_side: u32,
    steam: InSteam,
    steam_look: Option<Receiver<InSteam>>,
    /// The process that fills the game's page has been started by this window.
    attended: bool,
    work: Option<(SteamWork, Receiver<Result<SteamDone, String>>)>,
    /// The window was asked to close during `work`: it closes when that is done.
    close_after: bool,
}

impl Trophies {
    /// The picture of an achievement (or [`art::LOCK`]), made for `side` pixels of the screen.
    fn picture(&mut self, ctx: &egui::Context, id: u32, earned: bool, side: u32) -> egui::TextureId {
        if std::mem::replace(&mut self.pictures_side, side) != side {
            self.pictures.clear();
        }
        let made = self.pictures.entry((id, earned)).or_insert_with(|| {
            let pixels = art::picture(id, side, earned).into_iter().map(|[r, g, b]| Color32::from_rgb(r, g, b)).collect();
            ctx.load_texture(format!("achievement {id}"), egui::ColorImage::new([side as usize; 2], pixels), egui::TextureOptions::LINEAR)
        });
        made.id()
    }
}

/// Starts this launcher again, with no window, to fill the game's page while Steam runs.
fn attend_steam() -> anyhow::Result<()> {
    std::process::Command::new(std::env::current_exe()?).arg("--steam-page").spawn()?;
    Ok(())
}

/// The game's pictures for the library: its own from the store. Where they cannot be fetched, the
/// launcher's for a game not there yet (`new`), and none (what is there stays) for one that is.
fn steam_pictures(game_dir: &str, new: bool) -> Vec<crate::steam_art::Picture> {
    use crate::steam_art as art;
    let fetched = art::store_id(game_dir).and_then(|id| art::official(&id, &std::env::temp_dir()).ok());
    fetched.or_else(|| art::own().ok().filter(|_| new)).unwrap_or_default()
}

fn do_steam(work: SteamWork, layer: Option<&paths::Layer>, game_dir: &str) -> anyhow::Result<SteamDone> {
    use anyhow::Context;
    let steam = Steam::find().context("Steam was not found, or nobody has logged in to it")?;
    let exe = std::env::current_exe()?;
    let was_open = steam::running();
    // Fetched while Steam is still open: it is closed for no longer than the writing takes.
    let there = steam.shortcut(&exe);
    let pictures = match (work, there) {
        (SteamWork::Add, _) => steam_pictures(game_dir, there.is_none()),
        (SteamWork::Open, Some(id)) if !steam.pictured(id) => steam_pictures(game_dir, false),
        _ => Vec::new(),
    };
    let update = work == SteamWork::Add && there.is_some();
    let told = if update && pictures.is_empty() { SteamDone::NoPictures } else { SteamDone::Done };
    if update && !steam.would_change(&exe, &pictures)? {
        return Ok(if pictures.is_empty() { told } else { SteamDone::UpToDate });
    }
    // The question may have waited, and the pictures take a while.
    anyhow::ensure!(!paths::game_running(), "Close the game first");
    steam.close()?;
    let backups = layer.map(|l| l.home.join("steam-backup")).context("larp.exe not found");
    let done = match work {
        // Steam is closed now: a shortcut that is there is brought up to date with it.
        SteamWork::Open if there.is_none() => Ok(()),
        SteamWork::Open | SteamWork::Add => backups.and_then(|b| steam.add(&exe, &b, &pictures).map(|_| ())),
        SteamWork::Remove => backups.and_then(|b| steam.remove(&exe, &b)),
    };
    // Steam comes back as it was before, whatever became of the shortcut.
    if was_open || work == SteamWork::Open {
        let page = work != SteamWork::Remove && done.is_ok();
        steam.start(page)?;
        if page {
            attend_steam()?;
        }
    }
    done.map(|()| told)
}

impl App {
    /// Reads the achievements anew if the file changed, and looks at Steam, every two seconds
    /// while the page shows.
    fn look_at_trophies(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.trophies.steam_look
            && let Ok(found) = rx.try_recv()
        {
            self.trophies.steam = found;
            self.trophies.steam_look = None;
            // Steam is open for the page: whoever filled it may be gone, or be of an older version
            // or another folder. The one started here takes its place.
            if found == (InSteam::In { page: true }) && !std::mem::replace(&mut self.trophies.attended, true) {
                let _ = attend_steam();
            }
        }
        ctx.request_repaint_after(TROPHIES_LOOK);
        if self.trophies.looked.is_some_and(|t| t.elapsed() < TROPHIES_LOOK) {
            return;
        }
        self.trophies.looked = Some(std::time::Instant::now());
        match play::achievements_file(&self.s, self.root.layer.as_ref()) {
            Some(file) => {
                let time = std::fs::metadata(&file).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                if self.trophies.read.as_ref() != Some(&(file.clone(), time)) {
                    self.trophies.progress = Earned::load(&file);
                    self.trophies.read = Some((file, time));
                }
            }
            None => (self.trophies.progress, self.trophies.read) = (Earned::default(), None),
        }
        if self.trophies.steam_look.is_none() && self.trophies.work.is_none() {
            let (tx, rx) = channel();
            let wake = ctx.clone();
            std::thread::spawn(move || {
                let found = match (Steam::find(), std::env::current_exe()) {
                    (Some(s), Ok(exe)) => match s.shortcut(&exe) {
                        Some(_) => InSteam::In { page: crate::steam_page::open() },
                        None => InSteam::Out,
                    },
                    _ => InSteam::None,
                };
                let _ = tx.send(found);
                wake.request_repaint();
            });
            self.trophies.steam_look = Some(rx);
        }
    }

    /// Takes the end of a Steam button's work.
    fn poll_steam(&mut self, ctx: &egui::Context) {
        let Some((work, rx)) = &self.trophies.work else { return };
        let Ok(done) = rx.try_recv() else { return };
        let work = *work;
        self.trophies.work = None;
        self.trophies.looked = None;
        // The window was asked to close meanwhile; an error is shown first.
        if std::mem::take(&mut self.trophies.close_after) && done.is_ok() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        match (work, done) {
            (_, Err(e)) => {
                let text = fmt(self.tr("Steam: no se pudo.\n\n{0}", "Steam: não deu certo.\n\n{0}", "Steam: that did not work.\n\n{0}"), &[&e]);
                self.say(text, Kind::Error);
            }
            (_, Ok(SteamDone::NoPictures)) => {
                let text = self.tr(
                    "No se pudieron descargar las imágenes de la tienda. Las que ya estaban en Steam se quedan.",
                    "Não deu para baixar as imagens da loja. As que já estavam na Steam ficam.",
                    "The store's pictures could not be downloaded. The ones already in Steam stay.",
                );
                self.say(text, Kind::Warning);
            }
            (_, Ok(SteamDone::UpToDate)) => {
                let text = self.tr("El acceso y las imágenes ya están al día.", "O atalho e as imagens já estão atualizados.", "The shortcut and its pictures are up to date.");
                self.say(text, Kind::Info);
            }
            (SteamWork::Add, Ok(SteamDone::Done)) if !steam::running() => {
                let text = self.tr(
                    "El juego está en tu biblioteca de Steam.\n\n¿Abrir Steam ahora, con los logros en su página?",
                    "O jogo está na sua biblioteca da Steam.\n\nAbrir a Steam agora, com as conquistas na página dele?",
                    "The game is in your Steam library.\n\nOpen Steam now, with the achievements on its page?",
                );
                self.ask(text, Kind::Question, Then::Steam(SteamWork::Open));
            }
            _ => {}
        }
    }

    /// The window does not close while an update moves files, nor while Steam is closed for one of its buttons:
    /// the thread that opens it again would end with the window. It closes after that by itself.
    fn hold_close(&mut self, ctx: &egui::Context) {
        let steam = self.trophies.work.is_some();
        let installing = matches!(self.task.as_ref().map(|t| &t.work), Some(Work::Deps(_)));
        if self.leaving || !(steam || installing || self.updating()) || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if steam && !std::mem::replace(&mut self.trophies.close_after, true) {
            self.say(self.steam_busy(), Kind::Info);
        }
        // An update that moves files already ends in a moment, and opens the launcher again.
        let updating = self.updating() && !crate::recovery::moving();
        if (installing || updating) && !steam && !self.dialogs.iter().any(|d| matches!(d.yes, Then::CloseAnyway)) {
            let text = if updating { self.tr(
                "Hay una actualización en curso. Si cierras ahora se cancela y no cambia nada.\n\n¿Cerrar de todos modos?",
                "Há uma atualização em andamento. Se fechar agora, ela é cancelada e nada muda.\n\nFechar mesmo assim?",
                "An update is under way. Closing now cancels it, and nothing changes.\n\nClose anyway?",
            ) } else { self.tr(
                "Hay una instalación en curso. Si cierras ahora se cancela y habrá que empezar de nuevo.\n\n¿Cerrar de todos modos?",
                "Há uma instalação em andamento. Se fechar agora, ela é cancelada e terá de recomeçar.\n\nFechar mesmo assim?",
                "An install is under way. Closing now cancels it, and it has to start again.\n\nClose anyway?",
            ) };
            self.ask(text, Kind::Warning, Then::CloseAnyway);
        }
    }

    fn steam_busy(&self) -> &'static str {
        self.tr(
            "Steam se está cerrando y abriendo de nuevo. Espera a que termine: puede tardar un minuto.",
            "A Steam está fechando e abrindo de novo. Espere terminar: pode levar um minuto.",
            "Steam is closing and opening again. Wait for it to finish: it can take a minute.",
        )
    }

    /// A Steam button: asked about first where Steam has to close for it.
    fn ask_steam(&mut self, work: SteamWork) {
        if self.trophies.work.is_some() {
            return;
        }
        if paths::game_running() {
            self.say(self.t("m_close_game"), Kind::Warning);
            return;
        }
        if !steam::running() {
            self.start_steam(work);
            return;
        }
        if steam::game_running() {
            self.say(self.steam_game(), Kind::Warning);
            return;
        }
        let why = match work {
            SteamWork::Open => self.tr(
                "Para mostrar los logros en la página del juego, Steam tiene que cerrarse y abrirse de nuevo desde aquí.",
                "Para mostrar as conquistas na página do jogo, a Steam precisa fechar e abrir de novo por aqui.",
                "To show the achievements on the game's page, Steam has to close and open again from here.",
            ),
            SteamWork::Add => self.tr(
                "Steam guarda sus accesos al cerrarse, así que tiene que cerrarse para este cambio. Después se abre de nuevo, con los logros en la página del juego: para eso deja abierto, hasta que cierres Steam, un puerto de depuración (48763) que solo este PC alcanza. Mientras tanto, otro programa de este PC también podría controlar la ventana de Steam.",
                "A Steam grava os atalhos dela ao fechar, então precisa fechar para esta mudança. Depois ela abre de novo, com as conquistas na página do jogo: para isso fica aberta, até você fechar a Steam, uma porta de depuração (48763) que só este PC alcança. Enquanto isso, outro programa deste PC também poderia controlar a janela da Steam.",
                "Steam writes its shortcuts as it closes, so it has to close for this change. It opens again after, with the achievements on the game's page: for that, a debugging port (48763) that only this PC can reach stays open until you close Steam. Meanwhile another program on this PC could steer Steam's window too.",
            ),
            _ => self.tr(
                "Steam guarda sus accesos al cerrarse, así que tiene que cerrarse para este cambio. Después se abre de nuevo.",
                "A Steam grava os atalhos dela ao fechar, então precisa fechar para esta mudança. Depois ela abre de novo.",
                "Steam writes its shortcuts as it closes, so it has to close for this change. It opens again after.",
            ),
        };
        let ask = self.tr(
            "¿Cerrar Steam ahora? Una descarga en curso sigue después.",
            "Fechar a Steam agora? Um download em andamento continua depois.",
            "Close Steam now? A download under way goes on after.",
        );
        self.ask(format!("{why}\n\n{ask}"), Kind::Question, Then::Steam(work));
    }

    fn steam_game(&self) -> &'static str {
        self.tr(
            "Hay un juego de Steam abierto. Ciérralo primero: Steam tiene que cerrarse para esto.",
            "Há um jogo da Steam aberto. Feche ele primeiro: a Steam precisa fechar para isto.",
            "A Steam game is open. Close it first: Steam has to close for this.",
        )
    }

    fn start_steam(&mut self, work: SteamWork) {
        if self.trophies.work.is_some() {
            return;
        }
        // One may have been opened while the question stood.
        if steam::running() && steam::game_running() {
            self.say(self.steam_game(), Kind::Warning);
            return;
        }
        let layer = self.root.layer.clone();
        let game_dir = self.s.get("game_dir").to_owned();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(do_steam(work, layer.as_ref(), &game_dir).map_err(|e| format!("{e:#}")));
        });
        self.trophies.work = Some((work, rx));
    }

    fn trophies_page(&mut self, ui: &mut egui::Ui) {
        self.look_at_trophies(&ui.ctx().clone());
        egui::ScrollArea::vertical().id_salt("trophies").auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(34, 22)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let wide = ui.available_width() > 900.;
                let top = slot(ui, if wide { 158. } else { 158. * 2. + 12. });
                let (sum, card) = if wide {
                    let at = top.left() + top.width() * 0.5;
                    (Rect::from_min_max(top.min, pos2(at - 7., top.bottom())), Rect::from_min_max(pos2(at + 7., top.top()), top.max))
                } else {
                    (area(top.left(), top.top(), top.width(), 158.), area(top.left(), top.top() + 170., top.width(), 158.))
                };
                self.trophies_sum(ui, sum);
                self.steam_card(ui, card);
                ui.add_space(10.);
                self.trophies_filter(ui);
                ui.add_space(4.);
                if self.s.on("achievement_popup") {
                    self.trophies_popup(ui);
                    ui.add_space(6.);
                }
                self.trophies_list(ui, if wide { 2 } else { 1 });
            });
        });
    }

    /// How far the player is: a ring, the count, the points.
    fn trophies_sum(&self, ui: &egui::Ui, r: Rect) {
        let p = ui.painter();
        p.rect_filled(r, 14., c::CARD);
        p.rect_stroke(r, 14., Stroke::new(1., c::CARD_LINE), StrokeKind::Inside);
        let (earned, points) = self.trophies.progress.earned();
        let share = earned as f32 / LIST.len() as f32;
        let (at, radius) = (pos2(r.left() + 82., r.center().y), 50.);
        p.circle_stroke(at, radius, Stroke::new(8., c::FIELD));
        if earned > 0 {
            let steps = (share * 90.).ceil().max(2.) as usize;
            let arc: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let a = std::f32::consts::TAU * (share * i as f32 / steps as f32 - 0.25);
                    at + vec2(a.cos(), a.sin()) * radius
                })
                .collect();
            for end in [arc[0], arc[arc.len() - 1]] {
                p.circle_filled(end, 4., CORAL);
            }
            p.add(egui::Shape::line(arc, Stroke::new(8., CORAL)));
        }
        center(p, at, &format!("{}%", (share * 100.) as u32), face("head", 23.), c::WHITE);
        let (x, room) = (r.left() + 160., r.width() - 180.);
        let title = self.tr("Logros", "Conquistas", "Achievements").to_uppercase();
        fit(p, area(x, r.top() + 20., room, 44.), Align2::LEFT_CENTER, &title, face("poster", 36.), c::WHITE);
        let line = format!("{earned} / {}   ·   {points} / 1000 G", LIST.len());
        fit(p, area(x, r.top() + 66., room, 26.), Align2::LEFT_CENTER, &line, face("semibold", 17.), CORAL);
        let note = if self.trophies.progress.entries.is_empty() {
            self.tr(
                "Se desbloquean solos. Carga tu partida una vez y aparecen los que ya tenías.",
                "Desbloqueiam sozinhas. Carregue seu save uma vez e as que você já tinha aparecem.",
                "They unlock by themselves. Load your save once and the ones it has appear.",
            )
        } else {
            self.tr(
                "Se desbloquean solos mientras juegas. Se guardan en este PC.",
                "Desbloqueiam sozinhas enquanto você joga. Ficam neste PC.",
                "They unlock by themselves as you play. They are kept on this PC.",
            )
        };
        p.galley(pos2(x, r.top() + 98.), p.layout(note.to_owned(), desc(), c::SUB, room), c::SUB);
    }

    /// The game in Steam: what is so, and the buttons for it.
    fn steam_card(&mut self, ui: &mut egui::Ui, r: Rect) {
        let p = ui.painter().clone();
        p.rect_filled(r, 14., c::CARD);
        p.rect_stroke(r, 14., Stroke::new(1., c::CARD_LINE), StrokeKind::Inside);
        let blue = Color32::from_rgb(102, 192, 244);
        let (x, room) = (r.left() + 22., r.width() - 44.);
        txt(&p, pos2(x, r.top() + 28.), "STEAM", face("poster", 25.), c::WHITE);
        let state = self.trophies.steam;
        let working = self.trophies.work.is_some();
        let (word, tone) = match state {
            _ if working => (self.tr("Un momento…", "Um momento…", "One moment…"), GOLD),
            InSteam::Unknown => ("", c::DIM),
            InSteam::None => (self.tr("No está en este PC", "Não está neste PC", "Not on this PC"), c::DIM),
            InSteam::Out => (self.tr("El juego no está en tu biblioteca", "O jogo não está na sua biblioteca", "The game is not in your library"), c::SUB),
            InSteam::In { page: false } => (self.tr("En tu biblioteca", "Na sua biblioteca", "In your library"), blue),
            InSteam::In { page: true } => (self.tr("En tu biblioteca, con los logros", "Na sua biblioteca, com as conquistas", "In your library, with the achievements"), c::GOOD),
        };
        p.circle_filled(pos2(r.right() - 26., r.top() + 28.), 5., tone);
        fit(&p, area(x + 84., r.top() + 16., room - 104., 24.), Align2::RIGHT_CENTER, word, face("semibold", 13.5), tone);
        let note = match state {
            InSteam::In { page: true } => self.tr(
                "Mientras Steam siga abierto así, el juego muestra sus logros en su página.",
                "Enquanto a Steam ficar aberta assim, o jogo mostra as conquistas na página dele.",
                "While Steam stays open this way, the game shows its achievements on its page.",
            ),
            InSteam::In { page: false } => self.tr(
                "Abre Steam desde aquí para ver los logros en la página del juego. Usa un puerto que solo este PC alcanza, mientras Steam está abierto.",
                "Abra a Steam por aqui para ver as conquistas na página do jogo. Usa uma porta que só este PC alcança, enquanto a Steam está aberta.",
                "Open Steam from here to see the achievements on the game's page. It uses a port only this PC can reach, while Steam is open.",
            ),
            _ => self.tr(
                "Añade el juego a tu biblioteca, con portada, horas jugadas y sus logros. No cambia ningún otro juego.",
                "Coloque o jogo na sua biblioteca, com capa, horas jogadas e as conquistas dele. Nenhum outro jogo muda.",
                "Put the game in your library, with a cover, hours played and its achievements. No other game is changed.",
            ),
        };
        p.galley(pos2(x, r.top() + 48.), p.layout(note.to_owned(), desc(), c::SUB, room), c::SUB);
        if matches!(state, InSteam::Unknown | InSteam::None) {
            return;
        }
        let ready = !working && self.root.layer.is_some();
        let main = match state {
            InSteam::Out => Some((SteamWork::Add, self.tr("Añadir a Steam", "Adicionar à Steam", "Add to Steam"))),
            InSteam::In { page: false } => Some((SteamWork::Open, self.tr("Abrir Steam con los logros", "Abrir a Steam com as conquistas", "Open Steam with the achievements"))),
            InSteam::In { page: true } => Some((SteamWork::Add, self.tr("Actualizar portada y acceso", "Atualizar capa e atalho", "Update pictures and shortcut"))),
            _ => None,
        };
        let second = matches!(state, InSteam::In { .. }).then(|| (SteamWork::Remove, self.tr("Quitar", "Remover", "Remove")));
        let mut left = x;
        let mut asked = None;
        for (i, (work, label)) in main.into_iter().chain(second).enumerate() {
            let font = face("semibold", 13.5);
            let w = p.layout_no_wrap(label.to_owned(), font.clone(), c::WHITE).size().x + 34.;
            let b = area(left, r.bottom() - 48., w, 34.);
            left += w + 10.;
            let res = if ready { hit(ui, b, ("steam", i)) } else { ui.interact(b, ui.scope_id().with(("steam", i)), Sense::hover()) };
            let h = if ready { ease_hover(&res) } else { 0. };
            if work != SteamWork::Remove && ready {
                p.rect_filled(b, 8., c::ACCENT.lerp_to_gamma(c::ACCENT_HOVER, h));
            } else {
                p.rect_filled(b, 8., c::FIELD.lerp_to_gamma(c::FIELD_HOVER, h));
                p.rect_stroke(b, 8., Stroke::new(1., c::FIELD_LINE), StrokeKind::Inside);
            }
            center(&p, b.center(), label, font, if ready { c::WHITE } else { c::DIM });
            if ready && res.clicked() {
                asked = Some(work);
            }
        }
        if let Some(work) = asked {
            self.ask_steam(work);
        }
    }

    /// Which ones are listed, and the switch of the popup in the game.
    fn trophies_filter(&mut self, ui: &mut egui::Ui) {
        let r = slot(ui, 44.);
        let p = ui.painter().clone();
        let (earned, _) = self.trophies.progress.earned();
        let labels = [
            (self.tr("Todos", "Todas", "All"), LIST.len()),
            (self.tr("Desbloqueados", "Desbloqueadas", "Unlocked"), earned),
            (self.tr("Pendientes", "Faltando", "Locked"), LIST.len() - earned),
        ];
        let mut x = r.left();
        for (i, (label, n)) in labels.into_iter().enumerate() {
            let text = format!("{label}  {n}");
            let font = face("semibold", 13.5);
            let w = p.layout_no_wrap(text.clone(), font.clone(), c::WHITE).size().x + 28.;
            let b = area(x, r.top() + 5., w, 34.);
            x += w + 8.;
            let res = hit(ui, b, ("trophies", i));
            let on = self.trophies.filter == i;
            p.rect_filled(b, 17., if on { CORAL.gamma_multiply(0.22) } else { c::CARD.lerp_to_gamma(c::FIELD_HOVER, ease_hover(&res)) });
            p.rect_stroke(b, 17., Stroke::new(1., if on { CORAL } else { c::CARD_LINE }), StrokeKind::Inside);
            center(&p, b.center(), &text, font, if on { c::WHITE } else { c::SUB });
            if res.clicked() {
                self.trophies.filter = i;
            }
        }
        let w = (r.right() - x - 8.).clamp(0., 300.);
        if w > 190. {
            self.switch(ui, area(r.right() - w, r.top(), w, 44.), "achievement_popup", "achievement_popup", "achievement_popup_note", "\u{e7f4}");
        }
    }

    /// Where the popup stands in the game and how big it is: a small screen that shows it and is
    /// clicked where it is wanted, and the same by name.
    fn trophies_popup(&mut self, ui: &mut egui::Ui) {
        let places = [
            ("bottom", "Original"),
            ("top", self.tr("Arriba", "Em cima", "Top")),
            ("top-left", self.tr("Arriba a la izquierda", "Superior esquerdo", "Top left")),
            ("top-right", self.tr("Arriba a la derecha", "Superior direito", "Top right")),
            ("bottom-left", self.tr("Abajo a la izquierda", "Inferior esquerdo", "Bottom left")),
            ("bottom-right", self.tr("Abajo a la derecha", "Inferior direito", "Bottom right")),
        ];
        let sizes = [("small", self.tr("Pequeño", "Pequeno", "Small")), ("medium", self.tr("Mediano", "Médio", "Medium")), ("large", self.tr("Grande", "Grande", "Large"))];
        // The names of the places take a second line in a narrow window.
        let wide = |ui: &egui::Ui, label: &str| ui.painter().layout_no_wrap(label.to_owned(), face("semibold", 13.), c::WHITE).size().x + 26.;
        let all: f32 = places.iter().map(|(_, label)| wide(ui, label) + 7.).sum();
        let more = if all > ui.available_width() - 330. { 36. } else { 0. };
        let r = slot(ui, 140. + more);
        let p = ui.painter().clone();
        p.rect_filled(r, 14., c::CARD);
        p.rect_stroke(r, 14., Stroke::new(1., c::CARD_LINE), StrokeKind::Inside);
        let (place, size) = (self.s.get("achievement_place").to_owned(), self.s.get("achievement_size").to_owned());

        let screen = area(r.left() + 16., r.center().y - 54., 192., 108.);
        let by_click = popup_screen(ui, screen, &place, &size).map(|i| PLACES[i]);

        let x = screen.right() + 24.;
        let pills = |ui: &egui::Ui, top: f32, title: &str, names: &[(&'static str, &str)], now: &str| -> Option<&'static str> {
            txt(&p, pos2(x, top + 15.), title, face("semibold", 13.5), c::SUB);
            let (mut at, mut asked) = (pos2(x + 84., top), None);
            for &(value, label) in names {
                let w = wide(ui, label);
                if at.x + w > r.right() - 14. {
                    at = pos2(x + 84., at.y + 36.);
                }
                let b = area(at.x, at.y, w, 30.);
                at.x += w + 7.;
                let (res, on) = (hit(ui, b, ("popup", value)), value == now);
                p.rect_filled(b, 15., if on { CORAL.gamma_multiply(0.22) } else { c::FIELD.lerp_to_gamma(c::FIELD_HOVER, ease_hover(&res)) });
                p.rect_stroke(b, 15., Stroke::new(1., if on { CORAL } else { c::FIELD_LINE }), StrokeKind::Inside);
                center(&p, b.center(), label, face("semibold", 13.), if on { c::WHITE } else { c::SUB });
                if res.clicked() {
                    asked = Some(value);
                }
            }
            asked
        };
        let first = r.top() + 20.;
        let by_name = pills(ui, first, self.tr("Posición", "Posição", "Place"), &places, &place);
        let second = first + 40. + more;
        let by_size = pills(ui, second, self.tr("Tamaño", "Tamanho", "Size"), &sizes, &size);
        let note = self.tr(
            "Vale desde la próxima vez que abras el juego.",
            "Vale a partir da próxima vez que você abrir o jogo.",
            "Applies the next time you open the game.",
        );
        fit(&p, area(x, second + 38., r.right() - x - 16., 20.), Align2::LEFT_CENTER, note, desc(), c::DIM);

        // The original is one place and one size.
        let original = (by_name == Some("bottom")).then_some("medium");
        if let Some(v) = by_name.or(by_click) {
            self.s.set("achievement_place", v);
        }
        if let Some(v) = by_size.or(original) {
            self.s.set("achievement_size", v);
        }
    }

    fn trophies_list(&mut self, ui: &mut egui::Ui, across: usize) {
        let state = |a: &Achievement| self.trophies.progress.entries.get(&a.id).copied().unwrap_or_default();
        let filter = self.trophies.filter;
        let mut shown: Vec<_> = LIST.iter().map(|a| (a, state(a))).filter(|(_, e)| [true, e.earned, !e.earned][filter]).collect();
        // The unlocked first, the last one unlocked before the others; the rest in the game's order.
        shown.sort_by_key(|(_, e)| (!e.earned, std::cmp::Reverse(if e.earned { e.time } else { 0 })));
        if shown.is_empty() {
            let r = slot(ui, 90.);
            let text = if filter == 1 {
                self.tr("Todavía ninguno. Juega un poco.", "Nenhuma ainda. Vai lá jogar um pouco.", "None yet. Go play a little.")
            } else {
                self.tr("No falta ninguno.", "Não falta nenhuma.", "None left.")
            };
            center(ui.painter(), r.center(), text, body(), c::SUB);
            return;
        }
        let tag = self.lang.code();
        for row in shown.chunks(across) {
            let r = slot(ui, 78.);
            ui.add_space(4.);
            // A row out of sight takes its room and is not drawn.
            if !ui.is_rect_visible(r) {
                continue;
            }
            for (i, &(a, e)) in row.iter().enumerate() {
                let r = cell(r, i, across);
                let hidden = a.secret && !e.earned && !self.trophies.told.contains(&a.id);
                let res = hidden.then(|| hit(ui, r, ("secret", a.id)));
                let p = ui.painter();
                let (red, green, blue) = a.grade.colour();
                let tone = Color32::from_rgb(red, green, blue);
                panel(p, r, tone, false, res.as_ref().is_some_and(|h| h.hovered()));
                // On whole pixels: the picture is made for just as many.
                let ppp = p.ctx().pixels_per_point();
                let side = (56. * ppp).round();
                let corner = [r.left() + 13., r.center().y - 28.].map(|v| (v * ppp).round() / ppp);
                let picture = self.trophies.picture(p.ctx(), if hidden { art::LOCK } else { a.id }, e.earned, side as u32);
                p.image(picture, area(corner[0], corner[1], side / ppp, side / ppp), Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
                let points = if a.points > 0 { format!("{} G", a.points) } else { String::new() };
                let points_w = p.layout_no_wrap(points.clone(), strong(), tone).size().x;
                p.text(pos2(r.right() - 16., r.top() + 21.), Align2::RIGHT_CENTER, &points, strong(), if e.earned { tone } else { c::DIM });
                let (x, room) = (r.left() + 82., r.width() - 98.);
                let (name, about) = if hidden {
                    (
                        self.tr("Logro secreto", "Conquista secreta", "Secret achievement"),
                        self.tr("Haz clic para verlo (cuenta algo del juego).", "Clique para ver (conta algo da história).", "Click to see it (it gives something away)."),
                    )
                } else {
                    (a.name_in(tag), a.about.of(tag))
                };
                fit(p, area(x, r.top() + 9., room - points_w - 12., 24.), Align2::LEFT_CENTER, name, face("semibold", 15.5), if e.earned { c::WHITE } else { c::SUB });
                fit(p, area(x, r.top() + 31., room, 20.), Align2::LEFT_CENTER, about, desc(), if e.earned { c::SUB } else { c::DIM });
                if e.earned {
                    txt(p, pos2(x, r.top() + 61.), &paths::local_time(e.time as i64), small(), tone);
                } else if e.percent > 0 {
                    let bar = area(x, r.top() + 59., room - 48., 4.);
                    p.rect_filled(bar, 2., c::FIELD_LINE);
                    p.rect_filled(area(bar.left(), bar.top(), bar.width() * f32::from(e.percent) / 100., 4.), 2., CORAL);
                    p.text(pos2(r.right() - 16., bar.center().y), Align2::RIGHT_CENTER, format!("{}%", e.percent), small(), c::SUB);
                }
                if res.is_some_and(|h| h.clicked()) {
                    self.trophies.told.insert(a.id);
                }
            }
        }
    }
}

#[cfg(test)]
mod trophies_tests {
    use super::*;

    fn app(name: &str) -> (App, egui::Context, PathBuf) {
        let dir = std::env::temp_dir().join(format!("lumegx-trophies-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin").join("larp.exe"), b"x").unwrap();
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
        let mut app = App::new(Root::at(&dir), Some("pt".into()), Some(TROPHIES));
        app.s.set("game_dir", game.display().to_string());
        // Steam on the PC that runs the tests is not looked at.
        app.trophies.steam_look = Some(channel().1);
        app.trophies.steam = InSteam::Out;
        let ctx = egui::Context::default();
        fonts(&ctx);
        style(&ctx);
        (app, ctx, dir)
    }

    fn texts(app: &mut App, ctx: &egui::Context, size: (f32, f32), events: Vec<egui::Event>) -> Vec<(String, Pos2)> {
        // An empty channel whose sender is gone reads as closed, not as an answer.
        let input = egui::RawInput { screen_rect: Some(area(0., 0., size.0, size.1)), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| app.trophies_page(ui));
        });
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect().center())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_page_shows_what_the_game_kept_and_takes_a_change() {
        let (mut app, ctx, dir) = app("page");
        assert_eq!(app.page, TROPHIES);
        let has = |t: &[(String, Pos2)], s: &str| t.iter().any(|(x, _)| x == s);
        for size in [(1160., 622.), (900., 446.)] {
            let t = texts(&mut app, &ctx, size, vec![]);
            assert!(has(&t, "0 / 55   ·   0 / 1000 G"), "{t:?}");
        }
        let file = play::achievements_file(&app.s, app.root.layer.as_ref()).unwrap();
        assert_eq!(file, dir.join("data").join("7952987A").join("achievements.json"));
        let mut kept = Earned::default();
        kept.take(larp_achievements::Update { id: 13, percent: 100 }, 1_797_000_000);
        kept.save(&file).unwrap();
        app.trophies.looked = None;
        let t = texts(&mut app, &ctx, (1160., 622.), vec![]);
        assert!(has(&t, "1 / 55   ·   100 / 1000 G"), "{t:?}");
        assert!(has(&t, "Longa estrada") && has(&t, "Chegue a 100% do jogo."));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_secret_one_is_told_only_when_asked_or_unlocked() {
        let (mut app, ctx, dir) = app("secret");
        let size = (1160., 4000.);
        texts(&mut app, &ctx, size, vec![]);
        let t = texts(&mut app, &ctx, size, vec![]);
        let count = |t: &[(String, Pos2)], s: &str| t.iter().filter(|(x, _)| x == s).count();
        assert_eq!(count(&t, "Conquista secreta"), 28);
        assert_eq!(count(&t, "Vivendo no paraíso"), 0);
        // The first secret one of the list, clicked.
        let at = t.iter().find(|(x, _)| x == "Conquista secreta").unwrap().1;
        texts(&mut app, &ctx, size, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let click = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            texts(&mut app, &ctx, size, vec![click]);
        }
        let t = texts(&mut app, &ctx, size, vec![]);
        assert_eq!((count(&t, "Conquista secreta"), count(&t, "Vivendo no paraíso")), (27, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
