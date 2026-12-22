//! The LumeGX launcher (`LumeGX Launcher.exe`): what `launcher.ps1` did, as a native window with
//! no script behind it.
//!
//! Based on the Clancy launcher (ka1qux/clancy-larp v1.6.2, `clancy-launcher` and `clancy-net`,
//! GPL-3.0-or-later as this project); its own look here (`ui.rs`).
//!
//! Arguments: `--lang en|pt` (the launcher's language, over `LumeVista.lang`); `--page 0..8` (the
//! page it opens on); `--dry-run` (no window: prints what PLAY would write and start, to the
//! console it was started from); `--update` (no window: what the update button does, told
//! there); `--get-deps` (no window: the DLLs a new folder is offered, fetched and checked).
#![windows_subsystem = "windows"]

mod community;
mod lab;
mod deps;
mod paths;
mod play;
mod profiles;
mod services;
mod support;
mod settings; mod settings_check;
mod system;
mod launcher_audio;
mod texts;
mod ui;
mod update; mod recovery;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let lang = args.iter().position(|a| a == "--lang").and_then(|i| args.get(i + 1)).cloned();
    let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).and_then(|p| p.parse::<usize>().ok());
    let root = paths::Root::find();
    if args.iter().any(|a| a == "--dry-run") {
        std::process::exit(dry_run(&root));
    }
    if args.iter().any(|a| a == "--update") {
        std::process::exit(update_now(&root));
    }
    if args.iter().any(|a| a == "--get-deps") {
        std::process::exit(get_deps(&root));
    }
    // The window's scale (the button beside the language) is put back as the window is made,
    // at its size for it: no jump at start.
    let zoom: f32 = if std::fs::read_to_string(root.dir.join("LumeVista.zoom")).is_ok_and(|s| s.trim() == "125") { 1.25 } else { 1.0 };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1160. * zoom, 736. * zoom])
            .with_decorations(false)
            .with_min_inner_size([900.0, 560.0])
            .with_title("LumeGX  •  Vista")
            .with_icon(std::sync::Arc::new(ui::window_icon())),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "LumeGX",
        options,
        Box::new(move |cc| {
            ui::fonts(&cc.egui_ctx);
            lumegx_hero::fonts::install_wordmark(&cc.egui_ctx);
            ui::style(&cc.egui_ctx);
            cc.egui_ctx.set_zoom_factor(zoom);
            Ok(Box::new(ui::App::new(root, lang, page)))
        }),
    )
}

/// `--dry-run`: the files and the environment PLAY would write and the command it would start,
/// printed to the console this was started from; 1 when there is no layer or no game folder.
fn dry_run(root: &paths::Root) -> i32 {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: the parent's console, if it has one.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let mut s = play::load_settings(&root.ini(), root.layer.as_ref());
    // What the F10 menu changed, as the window takes it at its start.
    play::sync_from_game(&mut s, root.layer.as_ref());
    let Some(layer) = &root.layer else {
        println!("larp.exe not found (bin\\larp.exe, or larp.exe beside the launcher)");
        return 1;
    };
    if paths::game_exe(s.get("game_dir")) != paths::GameExe::Ok {
        println!("game folder not set or wrong in {}", root.ini().display());
        return 1;
    }
    if let Some(id) = paths::title_id(s.get("game_dir")) {
        let (file, menu) = play::menu_choices(&s, Some(layer));
        let data = layer.home.join("data").join(&id);
        for (name, values) in [("settings.ini", &file), ("menu_style.ini", &menu)] {
            for (k, v) in values {
                println!("{}: {k} = {v}", data.join(name).display());
            }
        }
    }
    let id = paths::title_id(s.get("game_dir"));
    for (k, v) in play::environment(&s, layer, id.is_some(), &paths::stamp_now()) {
        println!("{k}={v}");
    }
    println!("{} {}", layer.exe.display(), play::arguments(&s).join(" "));
    println!("log: {}", layer.home.join("logs").join("play.log").display());
    0
}

/// `--update`: the latest release checked and, if newer, installed over this folder, as the
/// window's update does; 0 when up to date or updated.
fn update_now(root: &paths::Root) -> i32 {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: the parent's console, if it has one.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    if !root.packaged {
        println!("not a release folder (no bin\\larp.exe beside the launcher)");
        return 1;
    }
    let release = match update::latest() {
        Ok(Some(r)) => r,
        Ok(None) => {
            println!("no release found");
            return 1;
        }
        Err(e) => {
            println!("check failed: {e:#}");
            return 1;
        }
    };
    println!("installed {}, latest {}", root.version, release.version_text());
    if !update::newer_stable(&root.version, release.version) {
        println!("up to date");
        return 0;
    }
    let progress: update::Progress = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    match update::install(root, &release, &progress) {
        Ok(()) => {
            println!("updated to {}", release.version_text());
            0
        }
        Err(e) => {
            println!("update failed: {e:#}");
            1
        }
    }
}

/// `--get-deps`: the Agility SDK, FSR and (with an NVIDIA card) DLSS into the layer's `bin`, as
/// a new folder is offered them; 0 when every one is in place.
fn get_deps(root: &paths::Root) -> i32 {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: the parent's console, if it has one.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let Some(layer) = &root.layer else {
        println!("larp.exe not found");
        return 1;
    };
    let mut sets = vec![deps::Set::Agility, deps::Set::Fsr];
    if system::has_nvidia() {
        sets.push(deps::Set::Dlss);
    }
    let progress: update::Progress = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let mut failed = 0;
    for set in sets {
        match deps::install(&layer.bin, set, &progress) {
            Ok(lines) => lines.iter().for_each(|l| println!("{l}")),
            Err(e) => {
                failed += 1;
                println!("{set:?}: FAILED - {e:#}");
            }
        }
    }
    i32::from(failed > 0)
}

