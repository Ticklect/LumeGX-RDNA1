//! `larp`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod advisor;
mod agility;
mod census;
mod constant_heap;
mod copyback;
mod discord;
mod heap_events;
mod hooks;
mod inspect;
mod mips;
mod mods;
mod ownheap;
#[cfg(windows)]
mod nvprofile;
mod pieces;
mod run;
mod shader;
mod stuck;
mod subrender;
mod translate;
mod ziplogs;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

/// The process's allocator: mimalloc v3 (3.3.2, as the `mimalloc` crate
/// bundles it with its default features), whose per-thread heaps keep the
/// translation workers and the recording threads from queueing on the
/// system heap's locks. It replaces no `malloc`: only what goes through
/// Rust's global allocator comes from mimalloc (ours, and the blocks
/// `XMemAllocDefault` takes with `std::alloc::alloc`), while the title's
/// CRT `malloc`, `XMemVirtualAlloc`, the graphics runtime and the driver
/// keep the system's heaps and `VirtualAlloc`, and no block is freed by an
/// allocator other than its own. Its memory comes from `VirtualAlloc` with
/// no fixed address, only a hint from 2 TiB up that falls back to an
/// address the OS picks when that range is taken, so its blocks normally
/// lie above 2^40 as the system heap's do: the same exposure, not a
/// guarantee. Freed pages are scheduled for decommit once
/// `MIMALLOC_PURGE_DELAY` (1000 ms by default) has passed, and that expiry
/// is checked while the allocator runs or collects, so idle time alone
/// does not promise the memory back; where much was freed at once it is
/// asked for (`larp_gpu::ownheap`). A block it cannot have is asked for
/// again for some seconds (`larp_gpu::Insisting`), and each is counted for
/// the log's line on what is held and not in use.
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: larp_gpu::Insisting<larp_gpu::Tallied<mimalloc::MiMalloc>> =
    larp_gpu::Insisting(larp_gpu::Tallied(mimalloc::MiMalloc));

/// In diagnostics builds every block of ours is counted on its way to
/// mimalloc (`larp_gpu` `copystat`'s memory lines). Only this binary's own
/// `diagnostics` feature selects it: other binaries and the tests, and a
/// build that turns on just `larp-gpu/diagnostics` (feature unification
/// included), leave their allocator uncounted and those counters at zero.
#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: larp_gpu::Insisting<larp_gpu::Tallied<larp_gpu::Counting<mimalloc::MiMalloc>>> =
    larp_gpu::Insisting(larp_gpu::Tallied(larp_gpu::Counting(mimalloc::MiMalloc)));

#[derive(Parser)]
#[command(
    name = "larp",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    /// Display language (e.g. en, de, fr, pl, tr, zh-CN, zh-TW, auto).
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`LARP_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`LARP_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory). Without
        /// it, the one chosen in the settings menu, else Series X.
        #[arg(long, value_enum)]
        console: Option<Console>,
        /// The title's budget for streamed memory (texture levels and
        /// geometry) in MB, in place of the one it sets for the console it
        /// sees: for a card with less memory than that console. Lower
        /// only; the title drops levels to fit. `auto`: chosen by the
        /// dedicated memory of the card the layer runs on.
        #[arg(long, value_name = "MB|auto", value_parser = run::stream_budget_arg)]
        stream_budget: Option<run::StreamBudget>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB")]
        card_budget: Option<u64>,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show the paths the environment gives (`LARP_GAME_DIR`,
    /// `LARP_CACHE_DIR`, `LARP_DATA_DIR`) and check them.
    Config,
    /// Bundle the latest logs and settings into a `.zip` with the Windows
    /// username stripped out for safe bug reports.
    ZipLogs,
    /// Export or import the F10 menu's settings as F10 > Export settings and
    /// Import settings do, with the game not running (the launcher's buttons).
    /// `controls.ini` is the one a run finds (`LARP_CONTROLS_INI` first).
    Settings {
        #[command(subcommand)]
        action: SettingsAction,
    },
    /// Print the graphics card a run uses: its name, its memory in MiB and its
    /// vendor, a tab between them (the launcher reads it).
    #[cfg(windows)]
    Adapter,
    /// Inspect or set NVIDIA's shader heap (driver setting `0x001ABC0F`) to
    /// 1024 or 2048 MiB to prevent `0x887A0005` Device Lost crashes.
    #[cfg(windows)]
    NvProfile {
        /// Set the shader heap to 1024 or 2048 MiB (requires Administrator).
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        /// Remove the "Larp (shader heap)" profile (requires Administrator).
        #[arg(long)]
        remove: bool,
        /// Extra executable names to include alongside `larp.exe`.
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SettingsAction {
    /// Write the export (the menu's three sections) to a file.
    Export {
        /// The title's layer settings (`<LARP_DATA_DIR>\<title id>\settings.ini`).
        #[arg(long, value_name = "INI")]
        settings: PathBuf,
        /// The file to write.
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Apply an export: unknown keys ignored, invalid values, folders and
    /// paths skipped, each value saved where the menu saves it.
    Import {
        /// The title's layer settings (`<LARP_DATA_DIR>\<title id>\settings.ini`).
        #[arg(long, value_name = "INI")]
        settings: PathBuf,
        /// The export to apply.
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
    },
    /// Say what in the settings files this build does not know or take (files of another or an
    /// older build): a line per fault, then `verdict`: `ok`, `clean` or `reset`.
    Check {
        /// The title's layer settings (`<LARP_DATA_DIR>\<title id>\settings.ini`).
        #[arg(long, value_name = "INI")]
        settings: PathBuf,
        /// `LARP_*` variables to check too, as `NAME=value;NAME=value`.
        #[arg(long, value_name = "LIST", default_value = "", allow_hyphen_values = true)]
        variables: String,
    },
    /// Take the faulty lines out of the settings files; the old files are kept beside them.
    Clean {
        /// The title's layer settings (`<LARP_DATA_DIR>\<title id>\settings.ini`).
        #[arg(long, value_name = "INI")]
        settings: PathBuf,
    },
    /// Set the settings files aside: every option at its default at the next start. Keys and
    /// saves are not touched.
    Reset {
        /// The title's layer settings (`<LARP_DATA_DIR>\<title id>\settings.ini`).
        #[arg(long, value_name = "INI")]
        settings: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
    /// A Series X that loads the title's own PS5 Pro graphics preset.
    Ps5Pro,
}

/// The DLLs `build.rs` has the linker leave out of the start, now that the
/// addresses the game needs below 4 GB are kept: OptiScaler and others
/// stand in for them in `bin`, and some make a device as they load, whose
/// driver takes that space (185 MB in one piece, without which the game ends
/// at `+0x19f4f58`).
fn load_held_back() {
    for dll in ["dxgi.dll", "d3d12.dll", "winmm.dll", "dbghelp.dll"] {
        let name: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        // SAFETY: a terminated name, searched for as the program's own
        // imports are.
        unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(name.as_ptr()) };
    }
}

fn main() -> Result<()> {
    ownheap::named();
    larp_core::logging::init();
    let _settled = larp_core::logqueue::Settled;
    larp_tracy::thread_name("larp-main");
    larp_tracy::wait_for_profiler();
    let cli = Cli::parse();
    larp_core::i18n::initialize(cli.lang.as_deref());
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `LARP_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = view_limit_from_env(std::env::var("LARP_VIEW_LIMIT").ok().as_deref()) {
                larp_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
        } => {
            // The start options chosen in the settings menu, where the
            // environment and the command line leave them.
            let (stream_budget, card_budget) = run::menu_choices(&exe, stream_budget, card_budget);
            if execute {
                larp_hle::modules::xmem::reserve_low4g_cushion();
                load_held_back();
                advisor::check();
                mods::load_mfg();
                mods::load_mods();
            }
            run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                stream_budget,
                card_budget,
                &title_args,
            )
            .inspect_err(|_| larp_core::runlog::did_not_start())
        }
        Command::Config => show_config(),
        Command::ZipLogs => ziplogs::run(),
        Command::Settings { action } => {
            // The note is the last line printed: the launcher shows it.
            let note = match action {
                SettingsAction::Export { settings, out } => larp_hle::settings::export_to(settings, &out),
                SettingsAction::Import { settings, file } => larp_hle::settings::import_from(settings, &file),
                SettingsAction::Check { settings, variables } => larp_hle::settings::check(&settings, &variables),
                SettingsAction::Clean { settings } => larp_hle::settings::clean(&settings),
                SettingsAction::Reset { settings } => larp_hle::settings::reset(&settings),
            }
            .map_err(|e| anyhow::anyhow!(e))?;
            println!("{note}");
            Ok(())
        }
        #[cfg(windows)]
        Command::Adapter => {
            let card = larp_gpu::host_adapter()?;
            println!("{}\t{}\t{:#06x}", card.name, card.memory_mb, card.vendor);
            Ok(())
        }
        #[cfg(windows)]
        Command::NvProfile { mb, remove, exes } => {
            let own = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let names = nvprofile::exe_names(own.as_deref(), &exes);
            if remove {
                nvprofile::remove()
            } else if let Some(mb) = mb {
                nvprofile::install(mb, &names)
            } else {
                nvprofile::status(&names)
            }
        }
    }
}

fn show_config() -> Result<()> {
    let cfg = larp_core::Config::load()?;
    let game = match &cfg.game_dir {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    let tag = larp_core::i18n::language();
    let lang_name = larp_core::i18n::language_name(tag).unwrap_or(tag);
    println!("language    : {tag} ({lang_name})");
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = larp_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the game directory (`LARP_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let game = larp_core::Config::load()?.game_dir;
    anyhow::ensure!(game.is_some(), "no paths given and LARP_GAME_DIR is not set");
    Ok(game.into_iter().collect())
}

/// Parses the diagnostic null-slot override. Trim shell-added whitespace, as other LARP switches do.
fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}
