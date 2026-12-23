use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<StreamBudget>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use larp_hle::{HleResolver, HostPolicy};
    use larp_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    larp_hle::modules::lifecycle::wait_for_previous();
    if execute {
        const BUILD: &str = env!("LUMEGX_BUILD");
        larp_core::runlog::started(BUILD);
        larp_loader::crash_records_name(BUILD);
        larp_gpu::on_card(larp_loader::crash_records_card);
    }
    let cfg = larp_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = larp_loader::prepare(&original)?;
    let original_hash = prepared.original_hash.clone();
    let hash = prepared.original_hash.to_hex();
    let build = larp_game::identify(&hash);
    match build {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let images = cfg.cache_subdir("images")?;
    larp_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // The pipelines play asks for on any PC.
    larp_hle::modules::d3d12x::use_shipped_pipelines(larp_game::hot_pipelines(&hash));
    // Our replacement shaders, before the title starts.
    larp_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    larp_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    // Keep an owner in this scope until the watchdog guard has joined its worker.
    let image = Arc::new(larp_loader::load(&prepared, &images)?);
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`larp_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = larp_loader::watchdog_heartbeat(image.base(), &original_hash) {
        larp_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }

    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    drop(original);
    larp_hle::runtime::set_main_image(image.base());
    larp_hle::runtime::set_image_path(image.base(), exe);
    larp_hle::modules::kernel::set_title_args(exe, title_args);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = larp_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    larp_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    larp_hle::modules::files::mount_at('T', &temp);
    larp_hle::runtime::set_title(larp_hle::runtime::Title { storage, ..title });
    // The achievements, kept beside the saves.
    if let Some(folder) = larp_hle::runtime::title().settings_file().parent() {
        larp_hle::achievements::start(folder);
    }
    // The command line's console, else the one chosen in the settings menu
    // (kept beside the settings file), else Series X.
    let chosen = larp_hle::settings::chosen_console(&larp_hle::runtime::title().settings_file());
    larp_hle::settings::console_from_command_line(console.is_some());
    let console = console.unwrap_or(if chosen == Some(true) { Console::SeriesS } else { Console::SeriesX });
    larp_hle::console::set(match console {
        Console::SeriesX | Console::Ps5Pro => larp_hle::console::Console::SeriesX,
        Console::SeriesS => larp_hle::console::Console::SeriesS,
    });
    println!("console        {}", larp_hle::console::current().name());
    larp_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = larp_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        larp_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let with_dlls = larp_hle::modules::bink::SkipIntro { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }

    // Native PlayStation button prompts (Cross / Circle / Square / Triangle / L1-R2 / Touchpad)
    // and PC Keyboard key-cap prompts:
    //   LARP_PROMPTS=auto (default): by the input asked for and the pads connected at the start
    //     ([`auto_prompt_style`]): key caps for mouse & keyboard or with no pad, PlayStation
    //     symbols for a DualSense/DS4, else the stock Xbox prompts
    //   LARP_PROMPTS=playstation|ps|dualsense: force PlayStation prompts
    //   LARP_PROMPTS=keys|keycaps|keyboard|kb: force PC keyboard key-cap prompts
    //   LARP_PROMPTS=xbox: keep stock Xbox prompts
    {
        let prompts_env = std::env::var("LARP_PROMPTS").ok();
        let env_lc = prompts_env.as_deref().map(|s| s.trim().to_ascii_lowercase());
        let style = match env_lc.as_deref() {
            Some("xbox") => None,
            Some("playstation" | "ps" | "dualsense") => Some(larp_game::prompts::Style::PlayStation),
            Some("keys" | "keycaps" | "keyboard" | "kb") => Some(larp_game::prompts::Style::KeyCaps),
            _ => auto_prompt_style(),
        };
        if let Some(style) = style {
            let label = match style {
                larp_game::prompts::Style::PlayStation => "PlayStation symbols",
                larp_game::prompts::Style::KeyCaps => "Keyboard key caps",
            };
            // Key caps of the keys mouse and keyboard binds while it is on (Darner's
            // bindings.ini, or the built-in mouse and keyboard's controls.ini), asked when
            // the icon movie is drawn, after the settings have switched it; else the
            // stand-in pad's.
            if style == larp_game::prompts::Style::KeyCaps {
                larp_game::prompts::use_bound_keys(larp_hle::modules::gameinput::prompt_keys);
            }
            if let Some(b) = build {
                match unsafe { larp_game::prompts::hook::install(&image, b.key_prompts, style) } {
                    Ok(()) => println!("prompts        {label}: hook placed"),
                    Err(refused) => println!("prompts        {label}: {refused}"),
                }
            }
        }
        larp_hle::modules::gameinput::install_dualsense_triggers();
    }
    // Reserve a virtual-only cushion below 4 GiB before the host D3D12 device
    // (e.g. AMD `amdxc64.dll`) is created, so the title's 32-bit descriptor
    // heap reservation always fits.
    larp_hle::modules::xmem::reserve_low4g_cushion();
    // Which processors title threads run on, before anything starts one.
    larp_hle::modules::placement::start();
    // What the audio path counts, said with the frame-rate line when LARP_FRAME_THREADS is set.
    larp_gpu::threadpol::on_health(larp_hle::modules::audio::health);
    // The settings file before the hooks that read it.
    larp_hle::settings::load(larp_hle::runtime::title().settings_file());
    if let Some(res) = larp_hle::settings::requested_resolution() {
        crate::hooks::ui_pool_for_resolution(
            &hash,
            image.base(),
            matches!(console, Console::SeriesS),
            res,
        );
    }
    if console == Console::Ps5Pro {
        crate::hooks::ps5_pro_preset(&hash, image.base());
    }
    crate::hooks::probe_tile_follows_quality(&hash, image.base());
    crate::hooks::gi_ultra_reflections(&hash, image.base());
    larp_loader::report_crashes();
    if let Some(places) = larp_game::faults::faults(&hash) {
        larp_loader::title_faults(image.base(), places);
    }
    // The last thing that happened was a host GPU failure, with no run ended in order since: device-removed
    // data on for this one, so that a failure again comes with the commands the card stood in
    // (ka1qux/clancy-larp 90dc05b4).
    let crashes = temp.with_file_name("crashes.log");
    let last_end = temp.with_file_name("last-end.txt");
    if std::env::var_os("LARP_D3D12_DRED").is_none()
        && let Ok(text) = std::fs::read_to_string(&crashes)
        && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        && last_crash_was_gpu_failure(&text, now.as_secs(), larp_core::runlog::last_end(&last_end))
    {
        larp_gpu::dred_after_crash();
        println!(
            "crashes       the last run ended in a host GPU failure: device-removed data is on until a run ends in order (LARP_D3D12_DRED=0 turns it off)"
        );
    }
    larp_loader::log_crashes_to(crashes);
    larp_core::runlog::ended_file(last_end);
    larp_hle::modules::kernel::report_host_aborts();
    larp_hle::runtime::use_console_timers();
    larp_gpu::awake::start();
    // Every thread's stack when the title stops for good (the stall observer).
    larp_hle::modules::d3d12x::stacks_at_stall(larp_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // `LARP_SAMPLE`: where the processor's time goes, sampled (any build).
    larp_loader::sample_on_schedule();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    // The title's clzero loops as native code on a host without clzero (an Intel one): no exception a loop.
    // SAFETY: the title's image is mapped and nothing of it runs yet.
    unsafe { larp_loader::clzero::run_zero_loops_natively(image.base()) };
    bvh_builder(&image, &hash)?;
    crate::hooks::constant_uploads(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    crate::hooks::audio_mix_unlock(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(StreamBudget::bytes)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::watchdog(&hash, image.base());
    crate::hooks::tint_lookup(&hash, image.base());
    crate::stuck::install(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::frame_reset_ask(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image)?;
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::rt_scene_pass(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::lod_scale(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::population(&hash, image.base());
    crate::hooks::local_shadows(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    // The mouse on the world map (build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { larp_hle::mapmouse::install(image.base()) };
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    crate::constant_heap::install(&hash, image.base());
    // Mouse and keyboard (`LARP_MNK=1`): the mouse camera hook, before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { larp_hle::mousehook::install(image.base()) };
    // Keyboard driving, flight keys and the vehicle camera auto-center switch
    // (`controls.ini`), after the camera hook it checks for.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { larp_hle::vehicle::install(&hash, image.base()) };
    // The vignette, film grain and lens flares switches (F10), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { larp_hle::screenfx::install(&hash, image.base()) };
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    larp_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Without a device nothing would be drawn, and the title would end at the first texture it
    // reads back, with a message about that.
    if let Some(why) = larp_gpu::no_device() {
        larp_loader::log_crash(&format!("larp: {why}"));
        anyhow::bail!(why);
    }
    // With the device known: whether it traces the title's probe rays.
    crate::hooks::gi_low_probes(&hash, image.base());
    // Start only after setup succeeds, immediately before title code can run.
    // The guard joins its worker before the mapped image is released.
    let _title_watchdog = quiet_title_watchdog(image.base(), &original_hash);
    // The game on the player's Discord profile (`LARP_DISCORD=1`), until this process ends.
    crate::discord::start(larp_hle::runtime::title().id);
    // SAFETY: imports are bound; from here on we run title code.
    let main =
        unsafe { image.clone().spawn_main(dlls, larp_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    larp_core::runlog::ended();
    println!("title exited with {code}");
    Ok(())
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `larp_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &larp_loader::LoadedImage, hash: &str) -> Result<()> {
    use larp_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `LARP_UPSCALER=off`: the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`larp_gpu::dlss`, `larp_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said. With neither (or `LARP_UPSCALER=off`) the pick
/// is detoured the other way: the title's own upscaler where it would take
/// FidelityFX, as a Series S does, since the console's FidelityFX passes
/// do not translate and its picture would stay black.
fn dlss(hash: &str, image: &larp_loader::LoadedImage) -> Result<()> {
    use larp_hle::dlss;
    let own_upscaler = || {
        if let Some(mode) = larp_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode)
            && crate::hooks::own_upscaler(image.base(), &mode)
        {
            println!("dlss           the title's own upscaler where it would take the console's FidelityFX");
        }
    };
    if !dlss::wanted() {
        own_upscaler();
        return Ok(());
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
    };
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let Some(mode) = larp_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode) else {
        not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    for (upscaler, name, prepared) in [(dlss::DLSS, "DLSS", dlss::prepare()), (dlss::FSR, "FSR", larp_hle::fsr::prepare()), (dlss::XESS, "XeSS", larp_hle::xess::prepare())] {
        match prepared {
            Ok(line) => {
                println!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                println!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        not_used("neither DLSS nor FSR is there");
        own_upscaler();
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (LARP_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`larp_hle::ffx::prepare`).
        for line in larp_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    larp_loader::dump_stacks_on_schedule();
    larp_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &larp_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !larp_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: larp_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: larp_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, larp_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, larp_loader::BindReport),
    ) -> Result<Option<usize>> {
        use larp_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = larp_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = larp_hle::HleResolver::new(self.host.clone());
                let old = larp_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = larp_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// `LARP_TITLE_WATCHDOG=0`: the title's watchdog is told to quit. It ends
/// the process when its heartbeat has not changed for 30 one-second ticks,
/// by writing to address 0 (`+0x23cf683`, which reads as a crash); larp
/// feeds the heartbeat while a draw waits for its pipeline, but a stall
/// elsewhere (stream-in, a long driver call) still trips it. In
/// VIctory-NVIDIA every run on an RTX 5060 Laptop that ended at
/// `+0x23cf683` had stood 30 s with its frames stopped first. The flag is
/// set again every half second, as the title may clear it while it starts.
/// Off by default: with it a real hang stays a hang instead of ending.
struct QuietTitleWatchdog {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for QuietTitleWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // Wake the worker immediately; joining guarantees it can no longer
            // touch the mapped image when run returns and drops it.
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) -> Option<QuietTitleWatchdog> {
    if !std::env::var("LARP_TITLE_WATCHDOG").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let Some(flag) = larp_loader::watchdog_quit_flag(base, hash) else {
        eprintln!(
            "LARP_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone"
        );
        return None;
    };
    eprintln!("LARP_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = std::sync::Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("larp-watchdog-off".to_owned())
        .spawn(move || {
            // SAFETY: the guard joins this worker before the mapped image is
            // dropped, so this writable byte remains valid for the worker's life.
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::park_timeout(std::time::Duration::from_millis(500));
            }
        });
    match worker {
        Ok(worker) => Some(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        }),
        Err(error) => {
            eprintln!(
                "LARP_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}"
            );
            None
        }
    }
}

/// The prompt style `LARP_PROMPTS=auto` picks, once at start (the icon movie
/// is redrawn once): key caps when mouse & keyboard is asked for
/// (`LARP_CONTROLS=mnk`) or no controller is connected, PlayStation symbols
/// for a DualSense/DS4, else the stock Xbox prompts (`None`). From upstream
/// larp's `auto_prompt_style`.
fn auto_prompt_style() -> Option<larp_game::prompts::Style> {
    use larp_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mode = gameinput::mouse::controls_mode();
    let style = pick_prompt_style(mode, gameinput::playstation_pad_present, gameinput::xinput_pad_present);
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(larp_game::prompts::Style::KeyCaps) => "key caps",
            Some(larp_game::prompts::Style::PlayStation) => "PlayStation",
            None => "Xbox",
        },
        "prompts: LARP_PROMPTS=auto picked the button style"
    );
    style
}

/// [`auto_prompt_style`]'s choice; the pad checks are asked only when needed
/// (an empty XInput slot is slow to answer).
fn pick_prompt_style(
    mode: larp_hle::modules::gameinput::mouse::ControlsMode,
    playstation_pad: impl FnOnce() -> bool,
    xinput_pad: impl FnOnce() -> bool,
) -> Option<larp_game::prompts::Style> {
    use larp_game::prompts::Style;
    use larp_hle::modules::gameinput::mouse::ControlsMode;
    if mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_pad() {
        Some(Style::PlayStation)
    } else if mode == ControlsMode::Pad || xinput_pad() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::pick_prompt_style;
    use larp_game::prompts::Style;
    use larp_hle::modules::gameinput::mouse::ControlsMode;

    #[test]
    fn mouse_and_keyboard_shows_keys_whatever_is_connected() {
        assert_eq!(pick_prompt_style(ControlsMode::Mnk, || true, || true), Some(Style::KeyCaps));
    }

    #[test]
    fn a_playstation_pad_shows_its_symbols() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || true, || false), Some(Style::PlayStation));
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || true, || false), Some(Style::PlayStation));
    }

    #[test]
    fn the_pad_input_or_an_xbox_pad_shows_the_xbox_buttons() {
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || false, || false), None, "pad asked for, none connected");
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || true), None, "an XInput pad connected");
    }

    #[test]
    fn automatic_with_no_pad_shows_keys() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || false), Some(Style::KeyCaps));
    }

    #[test]
    fn the_pad_checks_are_not_asked_for_mouse_and_keyboard() {
        let asked = std::cell::Cell::new(false);
        let _ = pick_prompt_style(ControlsMode::Mnk, || { asked.set(true); true }, || { asked.set(true); true });
        assert!(!asked.get());
    }
}

#[cfg(test)]
mod quiet_title_watchdog_tests {
    use super::QuietTitleWatchdog;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn dropping_the_guard_stops_and_joins_its_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_finished = Arc::clone(&finished);
        let worker = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_finished.store(true, Ordering::Release);
        });

        drop(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        });
        assert!(finished.load(Ordering::Acquire));
    }
}

/// The start options chosen in the settings menu (its own file beside the
/// title's settings file, `larp_hle::settings`): each variable the
/// environment does not set is set from it, each budget the command line
/// does not give is taken from it. Also reads NVIDIA's shader heap for the
/// menu. Run before anything reads them (the advisor, the mods, the title).
pub fn menu_choices(exe: &Path, stream: Option<StreamBudget>, card: Option<u64>) -> (Option<StreamBudget>, Option<u64>) {
    #[cfg(windows)]
    larp_hle::settings::shader_heap_is(crate::nvprofile::query_heap_mb("larp.exe"));
    let Ok(cfg) = larp_core::Config::load() else { return (stream, card) };
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = larp_hle::runtime::Title::from_manifest(&manifest);
    let Ok(storage) = cfg.data_subdir(&format!("{:08X}/storage", title.id)) else { return (stream, card) };
    let settings = storage.with_file_name("settings.ini");
    let value = |key: &str| larp_hle::settings::menu_value(&settings, key);
    let vars: [(&str, &'static str, fn(&str) -> Option<&'static str>); 7] = [
        ("prompts", "LARP_PROMPTS", |v| match v {
            "xbox" => Some("xbox"),
            "playstation" => Some("playstation"),
            "keys" => Some("keys"),
            _ => None,
        }),
        // Off has to be said: with nothing set they work whenever a DualSense is connected.
        ("ds_triggers", "LARP_DS_TRIGGERS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("mfg_unlocker", "LARP_MFG_UNLOCKER", |v| (v == "1").then_some("1")),
        ("fg_present_queue", "LARP_FG_PRESENT_QUEUE", |v| (v == "1").then_some("1")),
        ("perf_overlay", "LARP_PERF_OVERLAY", |v| match v {
            "1" => Some("1"),
            "compact" | "mini" => Some("compact"),
            _ => None,
        }),
        ("advisor", "LARP_NO_ADVISOR", |v| (v == "0").then_some("1")),
        ("stretch", "LARP_STRETCH", |v| (v == "1").then_some("1")),
    ];
    for (key, var, to) in vars {
        if std::env::var_os(var).is_some() {
            continue;
        }
        if let Some(to) = value(key).as_deref().and_then(to) {
            // SAFETY: at the start, before any thread of ours reads the environment.
            unsafe { std::env::set_var(var, to) };
            larp_hle::settings::set_by_menu(var);
            println!("settings       menu: {var}={to}");
        }
    }
    let budget = |key: &str| value(key).and_then(|v| v.parse::<u64>().ok()).filter(|&mb| mb > 0);
    // A number on the command line wins; then the menu's; `auto` only where neither gives one.
    let stream = match stream {
        Some(StreamBudget::Mb(mb)) => Some(StreamBudget::Mb(mb)),
        auto => budget("stream_budget").map(StreamBudget::Mb).or(auto),
    };
    (stream, card.or_else(|| budget("card_budget")))
}

/// `larp run --stream-budget`: a number of MB, or `auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamBudget {
    /// Chosen by the dedicated memory of the card the layer runs on
    /// (`larp_gpu::pager::auto_budget_mb`).
    Auto,
    Mb(u64),
}

impl StreamBudget {
    /// In bytes, as the pager takes it (`larp_gpu::pager::install`).
    fn bytes(self) -> u64 {
        match self {
            StreamBudget::Auto => larp_hle::pager::AUTO_BUDGET,
            StreamBudget::Mb(mb) => mb << 20,
        }
    }
}

/// Parses `--stream-budget`.
pub fn stream_budget_arg(text: &str) -> std::result::Result<StreamBudget, String> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("auto") {
        return Ok(StreamBudget::Auto);
    }
    text.parse::<u64>().map(StreamBudget::Mb).map_err(|_| format!("`{text}` is neither a number of MB nor auto"))
}

#[cfg(test)]
mod stream_budget_tests {
    use super::{StreamBudget, stream_budget_arg};

    #[test]
    fn a_number_or_auto() {
        assert_eq!(stream_budget_arg("3000"), Ok(StreamBudget::Mb(3000)));
        assert_eq!(stream_budget_arg("auto"), Ok(StreamBudget::Auto));
        assert_eq!(stream_budget_arg(" AUTO "), Ok(StreamBudget::Auto));
        assert!(stream_budget_arg("3 GB").is_err());
        assert_eq!(StreamBudget::Mb(3000).bytes(), 3000 << 20);
        assert_eq!(StreamBudget::Auto.bytes(), larp_hle::pager::AUTO_BUDGET);
    }
}

/// Whether the last entry of `crashes.log` (`text`) is a host GPU failure of
/// the last three days (`now` in Unix seconds) and no run ended in order after
/// it (`ended`, the time of the last that did). An entry starts with a line
/// `unix time <seconds>, process <id>`; the line after it says what ended the
/// run.
fn last_crash_was_gpu_failure(text: &str, now: u64, ended: Option<u64>) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().rposition(|l| l.starts_with("unix time ")) else {
        return false;
    };
    let when = lines[at]
        .strip_prefix("unix time ")
        .and_then(|rest| rest.split(',').next())
        .and_then(|n| n.trim().parse::<u64>().ok());
    let failure = lines.get(at + 1).is_some_and(|l| l.contains("host GPU failure"));
    failure && when.is_some_and(|t| now.checked_sub(t).is_some_and(|age| age <= 3 * 24 * 3600) && ended.is_none_or(|e| e <= t))
}

#[cfg(test)]
mod crash_log_tests {
    use super::last_crash_was_gpu_failure;

    const GPU: &str = "unix time 1796682035, process 12996
larp: host GPU failure: host GPU device removed after 12 submissions

";
    const NAMED: &str = "unix time 1796682035, process 12996, LumeGX 1.0.12 (commit 0123456789ab), run 20261222-084348, play log play-20261222-084348.log, AMD Radeon RX 5700 XT (1002:731f), driver 32.0.21045.29003
larp: host GPU failure: host GPU device removed after 12 submissions

";
    const TITLE: &str = "unix time 1796690291, process 14644
larp: unhandled exception 0x80000003 at larp-image.dll+0x1330a44
  rax 0x0
";

    #[test]
    fn only_a_recent_gpu_failure_as_the_last_entry_counts() {
        let now = 1796682035 + 3600;
        assert!(last_crash_was_gpu_failure(GPU, now, None));
        assert!(last_crash_was_gpu_failure(NAMED, now, None));
        // An exception of the title after it: the last entry is not a GPU failure.
        assert!(!last_crash_was_gpu_failure(&format!("{GPU}{TITLE}"), 1796690291 + 60, None));
        // Of a time still to come: the clock was set back since.
        assert!(!last_crash_was_gpu_failure(GPU, 1796682034, None));
        // Older than three days.
        assert!(!last_crash_was_gpu_failure(GPU, 1796682035 + 4 * 24 * 3600, None));
        assert!(!last_crash_was_gpu_failure("", now, None));
        assert!(!last_crash_was_gpu_failure("unix time x, process 1
larp: host GPU failure
", now, None));
    }

    #[test]
    fn a_run_ended_in_order_after_the_failure_turns_it_off() {
        let (failed, now) = (1796682035, 1796682035 + 3600);
        assert!(last_crash_was_gpu_failure(NAMED, now, Some(failed - 60)), "the run before the failure");
        assert!(!last_crash_was_gpu_failure(NAMED, now, Some(failed + 60)));
        // A failure again after that one turns it on again.
        let again = NAMED.replace("1796682035", "1796682935");
        assert!(last_crash_was_gpu_failure(&format!("{NAMED}{again}"), now, Some(failed + 60)));
    }
}
