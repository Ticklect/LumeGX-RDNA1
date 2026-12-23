//! Frame generation between the title's presented frames, by one of three
//! generators: NVIDIA's DLSS frame generation, AMD's FSR frame generation
//! ([`crate::fsrfg`]), or the layer's own ([`crate::mvfg`], MVFG, which
//! needs no vendor's runtime and is only used when named). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS and MVFG up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it. Each title frame
//! re-anchors the schedule at the first picture's present return (or, where
//! that picture must wait for spacing, at its deadline): a generated
//! picture more than half a step overdue is dropped rather than shown in
//! a bunch. The title's own picture is shown even when it cannot be evenly
//! spaced, unless the player explicitly allows a genuine frame to be dropped
//! for this reason ([`show_title_in_catch_up`], [`first_picture`]). The pictures themselves
//! are the same; only their times change, and at most one title frame's
//! pictures ever wait, so the added latency is bounded by one step.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::dlss::{Map, Params, succeeded};
use crate::host::{Host, HostList, transition};
use crate::object::This;

use larp_core::pacer::{
    FirstPicture, GENERATOR_COUNT, MOST_GENERATED, Shown, Waiting, count_over, count_under,
    first_picture, generated_missed, interval_us, kept_spaced_at, show_title_in_catch_up,
    percentile_ms, share_percent, smoothed_interval, step_for, waiting_after, waiting_from,
};
pub use larp_core::pacer::Generator;

mod retirement;
use retirement::{Completion, next_ticket};

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; GENERATOR_COUNT] = [const { OnceLock::new() }; GENERATOR_COUNT];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; GENERATOR_COUNT] = [const { OnceLock::new() }; GENERATOR_COUNT];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
}

/// The generator the default asks for, given which can generate: DLSS,
/// else FSR, else MVFG (the layer's own, the RDNA1 path), so a run where
/// neither vendor generator can work still generates instead of silently
/// not; DLSS last only to carry the error report when none can.
fn default_generator(can: impl Fn(Generator) -> bool) -> Generator {
    Generator::ALL.into_iter().find(|&g| can(g)).unwrap_or(Generator::Dlss)
}

/// Which generator answers for `asked` (1 DLSS, 2 FSR, 3 MVFG, else the
/// default): one named explicitly is honoured even where it cannot
/// generate ([`status`] says why -- never a silent switch of an explicit
/// choice); the default falls DLSS -> FSR -> MVFG-last.
fn pick_generator(asked: u32, can: impl Fn(Generator) -> bool) -> Generator {
    match asked {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Mvfg,
        _ => default_generator(can),
    }
}

fn chosen() -> Generator {
    pick_generator(ASKED_GENERATOR.load(Relaxed), can)
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            let mvfg = offered_by(Generator::Mvfg).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}; MVFG: {mvfg}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// The generator named by [`ask_generator`], if one was.
fn requested_generator() -> Option<Generator> {
    Generator::ALL
        .into_iter()
        .find(|g| g.index() as u32 + 1 == ASKED_GENERATOR.load(Relaxed))
}

/// `generator` at `count` generated to each of the title's, as a multiplier
/// (`FSR 2x`); no generator or no count: `off`.
fn fg_label(generator: Option<Generator>, count: u32) -> String {
    match (generator, count) {
        (Some(generator), 1..) => format!("{} {}x", generator.name(), count + 1),
        _ => "off".to_owned(),
    }
}

/// What was requested against what effectively runs, and why they differ:
/// the disclosure the log, the settings menu and the overlay share, so a
/// fallback (DLSS absent, FSR's 2x ceiling, a generator given up, a
/// launcher remap) is never silent. Disclosure only: nothing here changes
/// which generator runs, its count, or its pacing.
struct Disclosure {
    requested: String,
    effective: String,
    reason: Option<String>,
}

impl Disclosure {
    fn line(&self) -> String {
        match &self.reason {
            Some(reason) => format!(
                "frame generation disclosure: requested {}; effective {}; reason: {reason}",
                self.requested, self.effective
            ),
            None => format!(
                "frame generation disclosure: requested {}; effective {}; no fallback",
                self.requested, self.effective
            ),
        }
    }
}

/// The launcher's original choice where it remapped it for this card,
/// runtime or upscaler before launch (`LARP_FG_LAUNCHER_CHOICE`, set by
/// the launcher only then: e.g. `dlss 2x` chosen on a card with no NVIDIA
/// frame generation, written to the game as FSR 2x). Without it the game
/// log could only ever see the remapped request.
/// Set when the asks change after startup: the launcher's original
/// choice no longer describes what was asked for, so it stops being
/// disclosed against the new ask.
static LAUNCHER_STALE: AtomicBool = AtomicBool::new(false);

fn launcher_choice() -> Option<&'static str> {
    if LAUNCHER_STALE.load(Relaxed) {
        return None;
    }
    static CHOICE: OnceLock<Option<String>> = OnceLock::new();
    CHOICE
        .get_or_init(|| {
            std::env::var("LARP_FG_LAUNCHER_CHOICE")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
        .as_deref()
}

/// A launcher choice (`dlss 2x`) as [`fg_label`] writes it (`DLSS 2x`).
fn launcher_label(choice: &str) -> String {
    let (generator, factor) = choice.split_once(' ').unwrap_or((choice, ""));
    let name = match generator.to_ascii_lowercase().as_str() {
        "dlss" => "DLSS",
        "fsr" => "FSR",
        "mvfg" => "MVFG",
        "xess" => "XeSS",
        _ => generator,
    };
    if factor.is_empty() {
        name.to_owned()
    } else {
        format!("{name} {factor}")
    }
}

/// Requested against effective for one state of the asks and the offers
/// (`offers` by generator index, [`offered_by`]'s answers; `chosen` is
/// [`chosen`]'s pick, passed in so this stays a pure, tested function).
fn disclosure_for(
    requested: Option<Generator>,
    asked: u32,
    chosen: Generator,
    offers: &[Result<u32, String>; 3],
    launcher: Option<&str>,
) -> Disclosure {
    let (effective_generator, effective, most) = if asked == 0 {
        (None, 0, None)
    } else {
        match &offers[chosen.index()] {
            Ok(most) => (Some(chosen), asked.min(*most), Some(*most)),
            Err(_) => (None, 0, None),
        }
    };
    let requested_label = if asked == 0 {
        "off".to_owned()
    } else {
        match requested {
            Some(generator) => fg_label(Some(generator), asked),
            None => format!("default (DLSS else FSR else MVFG) {}x", asked + 1),
        }
    };
    let effective_label = fg_label(effective_generator, effective);
    let mut reasons: Vec<String> = Vec::new();
    if let Some(choice) = launcher
        && launcher_label(choice) != effective_label
    {
        reasons.push(format!(
            "launcher choice '{choice}' was remapped for this card/runtime/upscaler before launch"
        ));
    }
    if asked > 0 {
        match requested {
            Some(generator) => {
                if let Err(why) = &offers[generator.index()] {
                    reasons.push(format!(
                        "{} not available: {why}; a named generator has no substitute, so frame generation is off",
                        generator.name()
                    ));
                }
            }
            None if effective == 0 => {
                // The default found nothing: name all three answers,
                // DLSS -> FSR -> MVFG, so the log shows why even the
                // RDNA1 path could not generate.
                let why = |g: Generator| {
                    offers[g.index()]
                        .as_ref()
                        .err()
                        .cloned()
                        .unwrap_or_default()
                };
                reasons.push(format!(
                    "DLSS: {}; FSR: {}; MVFG: {}",
                    why(Generator::Dlss),
                    why(Generator::Fsr),
                    why(Generator::Mvfg)
                ));
            }
            None if chosen != Generator::Dlss => {
                // Cite every generator the default passed over: FSR
                // answering cites DLSS; MVFG answering (the RDNA1 case
                // where neither vendor generator can work) cites both.
                let absent: Vec<String> = Generator::ALL
                    .into_iter()
                    .take_while(|&g| g != chosen)
                    .filter_map(|g| match &offers[g.index()] {
                        Err(why) => Some(format!("{} not available: {why}", g.name())),
                        Ok(_) => None,
                    })
                    .collect();
                if !absent.is_empty() {
                    reasons.push(format!(
                        "{}; the default falls back to {}",
                        absent.join("; "),
                        chosen.name()
                    ));
                }
            }
            None => {}
        }
        if let Some(most) = most
            && effective < asked
        {
            reasons.push(format!(
                "{} offers at most {}x; requested {}x is clamped to {}x",
                chosen.name(),
                most + 1,
                asked + 1,
                effective + 1
            ));
        }
    }
    Disclosure {
        requested: launcher.map(launcher_label).unwrap_or(requested_label),
        effective: effective_label,
        reason: (!reasons.is_empty()).then(|| reasons.join("; ")),
    }
}

/// The disclosure for the asks and offers as they stand now. XeSS frame
/// generation, asked for in the launcher, is its own generator: while it
/// is asked for, it (or its failure to be made) is the effective answer.
fn current_disclosure() -> Disclosure {
    if crate::xefg::on() {
        let asked = crate::xefg::asked_multiplier();
        let requested = format!("XeSS {asked}x (launcher)");
        return match crate::xefg::status() {
            // Generating, at the multiplier actually shown (which the
            // card may have clamped below the one asked for).
            Some((_, shown)) => Disclosure {
                requested,
                effective: format!("XeSS {shown}x"),
                reason: (shown != asked).then(|| {
                    format!("the card offers at most {shown}x; requested {asked}x is clamped to {shown}x")
                }),
            },
            // Asked for but not generating yet: at startup its swap
            // chain is still to be made; if it is refused, its own
            // warning (with the asked multiplier) says so, and the
            // menu/overlay keep showing the asked-for state.
            None => Disclosure {
                requested,
                effective: "not generating yet".to_owned(),
                reason: Some(
                    "XeSS frame generation's swap chain is pending or was refused (its line says which)"
                        .to_owned(),
                ),
            },
        };
    }
    let offers = Generator::ALL.map(offered_by);
    disclosure_for(
        requested_generator(),
        asked(),
        chosen(),
        &offers,
        launcher_choice(),
    )
}

/// The last disclosure line logged, so repeated settings applies and
/// presents do not repeat it; a changed line is a changed answer.
static LAST_DISCLOSED: Mutex<Option<String>> = Mutex::new(None);

/// Logs the requested-vs-effective line when it has changed (`context`:
/// startup, an asked-for change, a generator given up). Nothing is logged
/// before [`prepare`] has probed the generators: the offers are not known
/// yet, and the startup line in [`prepare`] covers the asks as they then
/// stand.
fn disclose_change(context: &str) {
    if OFFERED.iter().any(|offered| offered.get().is_none()) {
        return;
    }
    let line = current_disclosure().line();
    let mut last = held(&LAST_DISCLOSED);
    if last.as_deref() != Some(line.as_str()) {
        tracing::info!("{line} ({context})");
        *last = Some(line);
    }
}

/// For the performance panel: what was asked for, where it is not what
/// runs now (`DLSS 4x` beside `FSR 2x`, or beside `off`); `None` where
/// what runs is what was asked for.
pub(crate) fn overlay_asked() -> Option<String> {
    let running_label = fg_label(running(), generated_each());
    if let Some(choice) = launcher_choice()
        && launcher_label(choice) != running_label
    {
        return Some(launcher_label(choice));
    }
    let asked = asked();
    if asked == 0 {
        return None;
    }
    match requested_generator() {
        Some(generator) if running_label != fg_label(Some(generator), asked) => {
            Some(fg_label(Some(generator), asked))
        }
        Some(_) => None,
        // The default: a multiplier that did not survive, or FSR/MVFG
        // answering for it (DLSS else FSR else MVFG).
        None if generated_each() != asked => Some(format!("{}x", asked + 1)),
        None if running() != Some(Generator::Dlss) => Some(format!("default {}x", asked + 1)),
        None => None,
    }
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
/// A count the generator cannot reach is disclosed in the log at once
/// ([`disclose_change`]), not silently clamped.
pub fn ask(count: u32) -> u32 {
    let count = count.min(MOST_GENERATED);
    if ASKED.swap(count, Relaxed) != count && held(&LAST_DISCLOSED).is_some() {
        LAUNCHER_STALE.store(true, Relaxed);
    }
    disclose_change("asked-for change; takes effect at the title's next present");
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 MVFG; `None`: the default,
/// DLSS where it can generate, else FSR, else MVFG), from any thread at
/// any time; taken at the title's next present. A generator that is not
/// there is disclosed in the log at once ([`disclose_change`]).
pub fn ask_generator(which: Option<u32>) {
    let which = match which {
        Some(n @ 1..=3) => n,
        _ => 0,
    };
    if ASKED_GENERATOR.swap(which, Relaxed) != which && held(&LAST_DISCLOSED).is_some() {
        LAUNCHER_STALE.store(true, Relaxed);
    }
    disclose_change("asked-for change; takes effect at the title's next present");
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    // Intel's swap chain generates in this run (`crate::xefg`, chosen in the launcher at the start): the F10 entries
    // for frame generation wait until a run without it.
    if crate::xefg::presents() {
        let asked = crate::xefg::asked_multiplier();
        return match crate::xefg::status() {
            Some((version, shown)) if shown != asked => {
                format!(
                    "Intel XeSS {version} {shown}x generates (chosen in the launcher; {asked}x was asked for); these entries count in a run without it."
                )
            }
            Some((version, shown)) => {
                format!(
                    "Intel XeSS {version} {shown}x generates (chosen in the launcher); these entries count in a run without it."
                )
            }
            None => format!(
                "Intel XeSS frame generation is on (chosen in the launcher; {asked}x asked for), waiting for the upscaler's frames; these entries count in a run without it."
            ),
        };
    }
    let asked = asked();
    if asked == 0 && launcher_choice().is_none() {
        return String::new();
    }
    // Requested against effective, where they differ (a clamp, a default
    // fallback, a named generator that is not there, a launcher remap):
    // appended to whatever the status otherwise says.
    let disclosure = current_disclosure();
    let fallback = disclosure.reason.as_ref().map(|reason| {
        larp_core::i18n::format(
            "status.fg_fallback",
            &[&disclosure.requested, &disclosure.effective, reason],
        )
    });
    if asked == 0 {
        // Only a launcher remap to disclose (its choice was written off).
        return fallback.unwrap_or_default();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => {
            let said = larp_core::i18n::format("status.not_there", &[&why]);
            return match fallback {
                Some(note) => format!("{said} {note}"),
                None => said,
            };
        }
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        let said = larp_core::i18n::text("status.fg_needs_upscaler").to_owned();
        return match fallback {
            Some(note) => format!("{said} {note}"),
            None => said,
        };
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        larp_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => {
                larp_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)])
            }
            Generator::Fsr => larp_core::i18n::format(
                "status.fg_fsr_active",
                &[&count, &(count + 1), &fsr_version()],
            ),
            Generator::Mvfg => {
                larp_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)])
            }
        }
    };
    if let Some(note) = fallback {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// For the performance panel: the version AMD's runtime named for the last
/// FSR frame generation context made, if one was.
pub(crate) fn fsr_version_made() -> Option<String> {
    held(&FSR_RUNS).clone()
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(*most)),
        _ => (generator, 0),
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
                Generator::Mvfg => available_mvfg(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    // The startup disclosure: requested against effective, with the
    // reason for any fallback, even where the answer is simply off
    // (which the old line left indistinguishable from off by choice).
    let line = current_disclosure().line();
    *held(&LAST_DISCLOSED) = Some(line.clone());
    lines.push(format!("{line} (at startup; changed in the layer's menu, made at the first present it is on for)"));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {init_result:?}; the model nvngx_dlssg.dll is looked for in the model folder LARP_DLSS_PATH)"
        ));
    }
    Ok(most.unwrap_or(1).clamp(1, MOST_GENERATED))
}

/// The layer's own generator needs only the frame's inputs, which come with
/// the title's upscaler dispatch.
fn available_mvfg() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(crate::mvfg::MOST)
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
}

static COPIES: Mutex<Option<Arc<InputCopies>>> = Mutex::new(None);

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; GENERATOR_COUNT] = [const { AtomicU64::new(0) }; GENERATOR_COUNT];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; GENERATOR_COUNT] = [const { AtomicU64::new(0) }; GENERATOR_COUNT];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
/// Generated pictures let go in all, and by why: more than half a step
/// overdue at their deadline ([`generated_missed`]), superseded by the
/// next title frame before they were due, and let go for a resize. The
/// title's own picture let go in catch-up, where showing it would have
/// bunched it against its neighbours, is counted apart.
static DROPPED: AtomicU64 = AtomicU64::new(0);
static DROPPED_OVERDUE: AtomicU64 = AtomicU64::new(0);
static DROPPED_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static DROPPED_RESIZE: AtomicU64 = AtomicU64::new(0);
static KEPT_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Off unless explicitly requested: spacing alone must not discard a genuine frame.
fn drop_title_for_spacing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FG_DROP_TITLE_FOR_SPACING").is_ok_and(|v| v.trim() == "1"))
}

/// Deadline against show for the pictures that waited: how many, how late
/// in all (microseconds, never negative) and the latest.
static DEADLINE_SHOWS: AtomicU64 = AtomicU64::new(0);
static DEADLINE_LATE_US: AtomicU64 = AtomicU64::new(0);
static DEADLINE_LATE_MAX_US: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; GENERATOR_COUNT] = [const { AtomicU64::new(0) }; GENERATOR_COUNT];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let mut slot = held(&COPIES);
    if let Some(copies) = slot.as_ref().filter(|c| c.made_for == [depth_key, vectors_key]) {
        return Some(copies.clone());
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    *slot = Some(made.clone());
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    if generated_each() == 0 && !crate::xefg::on() {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else { return };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list().ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list().CopyResource(&copies.depth, depth);
        list.list().CopyResource(&copies.vectors, vectors);
        list.list().ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
    };
    let key = title_list as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next: our copies of its depth
/// and motion vectors (kept by the layer until the next dispatch), the part of the motion vectors used, their scale, the
/// jitter, a reset, the flags, and the camera as world-to-view and view-to-clip matrices (row vectors, row-major), if
/// the title's record is its camera. From MrEikka/jaxe.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// The part of the depth in use.
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = held(&SUBMITTED).take()?;
    let camera = i.camera.as_ref().and_then(|c| View::of(c, &i)).map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        render: i.render,
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
struct View {
    /// Camera space to the world, and back.
    to_world: M4,
    from_world: M4,
    /// Camera space to clip space without jitter, and back.
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    /// Radians.
    fov: f32,
    aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(inputs.planes[0].min(inputs.planes[1])), f64::from(inputs.planes[0].max(inputs.planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(inputs.fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if inputs.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

/// Lists of ours and the fence behind them: one set for generation (under
/// [`PRESENTING`]) and one for showing pictures (under [`SHOWING`]), so
/// recording a generation, feature creation included, never holds the
/// lock the pacer shows under, and a pacer show never holds the lock a
/// title present generates under. Both run on the graphics queue, so a
/// show submitted before a generation reads the pictures as they were
/// before that generation overwrites them; [`present`] records the
/// generation first and submits it only after what waited has been
/// caught up with, which is what orders the two.
struct OwnLists {
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
}

// SAFETY: host objects that are free-threaded (a fence, lists used by
// whoever holds the lock over them) and plain values.
unsafe impl Send for OwnLists {}

impl OwnLists {
    fn new(host: &Host) -> Option<OwnLists> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(OwnLists { fence, sent: 0, lists: Vec::new(), retiring: Vec::new() })
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has) and closes it, without running
    /// it: the list's index for [`OwnLists::submit`], or none if there
    /// was no list or it did not record.
    fn record(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<usize> {
        let finished = self.completion();
        finished.reap(&mut self.retiring);
        let index = match self.lists.iter().position(|l| finished.retires(l.sent)) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        crate::host::close_list(&list)?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return None;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                crate::host::close_list(&own.list)
            })()
        };
        match recorded {
            Ok(()) => Some(index),
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not record");
                None
            }
        }
    }

    /// An error after queue execution may be a failed trailing Signal, not a
    /// failed Execute. Never resume the fallback or release its inputs on error.
    fn submit(&mut self, host: &Host, index: usize) -> bool {
        let next = next_ticket(self.sent).unwrap_or_else(|| {
            crate::host::fail(format_args!("frame generation: exhausted valid fence ticket numbers"))
        });
        let own = &mut self.lists[index];
        if let Err(error) = host.run_own(&own.list, &self.fence, next) {
            crate::host::fail(format_args!(
                "frame generation: cannot prove whether submission for ticket {next} ran: {error}"
            ));
        }
        self.sent = next;
        own.sent = next;
        true
    }

    /// Records and runs at once ([`OwnLists::record`], [`OwnLists::submit`]).
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        self.record(host, record).is_some_and(|index| self.submit(host, index))
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    fn completion(&self) -> Completion {
        // SAFETY: this set owns the fence. MAX means removal on native D3D12.
        Completion::observed(unsafe { self.fence.GetCompletedValue() }).unwrap_or_else(|| {
            crate::host::fail(format_args!("frame generation: device removed while reading its fence"))
        })
    }

    /// A destructive disable/resize can release lists, surfaces and feature
    /// contexts. Only a verified fence value permits it. A deadline, a stale
    /// event, a removed device, or failure to arrange/observe the signal cannot.
    fn wait(&self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::CreateEventW;
        if self.completion().retires(self.sent) { return; }
        // SAFETY: a fresh, auto-reset, non-signalled event, not shared with another wait.
        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap_or_else(|err| {
            crate::host::fail(format_args!("frame generation: creating retirement event: {err}"))
        });
        // SAFETY: both objects stay live; on registration failure we end the run.
        if let Err(err) = unsafe { self.fence.SetEventOnCompletion(self.sent, event) } {
            crate::host::fail(format_args!("frame generation: arming retirement ticket {}: {err}", self.sent));
        }
        // SAFETY: the event was just armed for this fence and ticket only.
        let outcome = larp_core::diag::fence_wait(|| unsafe {
            crate::cardwait::wait(event, "frame-generation retirement", crate::cardwait::Mode::Essential,
                &crate::host::device_removed, &|| {})
        });
        if outcome != crate::cardwait::Outcome::Completed || !self.completion().retires(self.sent) {
            crate::host::fail(format_args!(
                "frame generation: retirement of ticket {} not proven ({outcome:?}); refusing resource reuse",
                self.sent
            ));
        }
        // SAFETY: only the caller owns this handle; registration is proven complete.
        let _ = unsafe { CloseHandle(event) };
    }
}

/// The showing side, under its own lock: the pictures waiting for their
/// deadlines, what they are shown from and in, and when the last picture
/// was shown. [`pacer`] holds only this lock; a title present takes it
/// briefly to catch up and to put the next pictures in, never across
/// generation or feature creation. Lock order is [`PRESENTING`] then
/// [`SHOWING`]; nothing takes them the other way.
struct Showing {
    lists: OwnLists,
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers, as of the title
    /// frame whose pictures wait: what still waits is shown in the window
    /// as it was when it was made.
    window: ([u32; 2], DXGI_FORMAT),
    /// The pictures the waiting ones (or the next ones put in) are shown
    /// from.
    pictures: Option<Arc<Pictures>>,
    waiting: VecDeque<Waiting>,
    /// When the last picture's present returned.
    last_shown: Option<Instant>,
}

// SAFETY: host objects that are free-threaded (a swap chain, lists used
// by whoever holds the lock) and plain values.
unsafe impl Send for Showing {}

static SHOWING: Mutex<Option<Showing>> = Mutex::new(None);

/// Told when [`Showing::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Showing {
    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented. When it was
    /// shown (its present's return), if it was; `deadline` is what it
    /// waited for, where it waited, counted against the show.
    fn show(&mut self, host: &Host, shown: Shown, deadline: Option<Instant>) -> Option<Instant> {
        let Some(pictures) = self.pictures.clone() else { return None };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => pictures.generated.get(i)?,
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return None };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.lists.run(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                // Under AMD's swap chain the planes over the picture (the
                // interface) are drawn by its present callback over every
                // picture it shows (`crate::fsrfg::set_interface`), so they
                // go through no generation: here only the picture.
                let amd_ui = crate::fsrfg::proxy() && running() == Some(Generator::Fsr);
                if amd_ui {
                    crate::fsrfg::set_interface(Some(crate::fsrfg::UiPlanes {
                        planes: pictures.over.clone(),
                        size,
                        format,
                    }));
                }
                // The fused scene+interface draw where asked for
                // (`crate::planes::record_fused`); under AMD's swap chain
                // the interface is its callback's, so nothing to fuse.
                let mut fused_done = false;
                if !whole || (!amd_ui && !pictures.over.is_empty()) {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole && !amd_ui && !pictures.over.is_empty() && crate::planes::fused_asked() {
                        fused_done = crate::planes::record_fused(
                            host,
                            list,
                            &back,
                            size,
                            format,
                            source,
                            DXGI_FORMAT(pictures.made_for.2),
                            &pictures.over[0].0,
                            pictures.over[0].1,
                        );
                    }
                    if !whole && !fused_done {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    if !amd_ui {
                        let rest = if fused_done { &pictures.over[1..] } else { &pictures.over[..] };
                        for (plane, viewed) in rest {
                            crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                        }
                    }
                }
                {
                    use crate::planes::PresentPath;
                    let shown_over: &[(ID3D12Resource, DXGI_FORMAT)] =
                        if amd_ui { &[] } else { &pictures.over };
                    let path = match (whole, shown_over.is_empty(), fused_done) {
                        (_, _, true) => PresentPath::Fused,
                        (true, true, _) => PresentPath::Copy,
                        (true, false, _) => PresentPath::CopyBlend,
                        (false, true, _) => PresentPath::Draw,
                        (false, false, _) => PresentPath::DrawBlend,
                    };
                    let over_px: Vec<u64> = pictures
                        .over_for
                        .iter()
                        .take(shown_over.len())
                        .map(|plane| plane.0 * u64::from(plane.1))
                        .collect();
                    crate::planes::count_present(
                        path,
                        u64::from(pictures.made_for.0) * u64::from(pictures.made_for.1),
                        &over_px,
                        u64::from(size[0]) * u64::from(size[1]),
                        format,
                    );
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.lists.retire(Box::new(panel));
        }
        if !ran {
            return None;
        }
        let shown_at = self.present();
        self.last_shown = Some(shown_at);
        if let Some(at) = deadline {
            let late_us = shown_at.saturating_duration_since(at).as_micros().min(u128::from(u64::MAX)) as u64;
            DEADLINE_SHOWS.fetch_add(1, Relaxed);
            DEADLINE_LATE_US.fetch_add(late_us, Relaxed);
            DEADLINE_LATE_MAX_US.fetch_max(late_us, Relaxed);
        }
        Some(shown_at)
    }

    fn present(&self) -> Instant {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        // SAFETY: our swap chain, whose current buffer a list on the queue writes.
        crate::host::presented(unsafe { self.swap_chain.Present(0, crate::host::present_flags()) });
        PRESENTED.fetch_add(1, Relaxed);
        larp_core::diag::generated_shown();
        shown_pacing();
        Instant::now()
    }

    /// The title's next frame is here (or generation is going off): of
    /// what still waits, the generated pictures are let go and the
    /// title's own picture is shown unless explicit opt-in spacing says it
    /// cannot be spaced. When the kept picture
    /// was shown, if it was, for the next schedule to space from.
    fn catch_up(&mut self, host: &Host) -> Option<Instant> {
        let now = Instant::now();
        let waiting = std::mem::take(&mut self.waiting);
        let mut kept_shown_at = None;
        for w in waiting {
            match w.shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                    larp_core::diag::add(larp_core::diag::C::GenDropped, 1);
                    if generated_missed(w.at, now, w.step) {
                        DROPPED_OVERDUE.fetch_add(1, Relaxed);
                    } else {
                        DROPPED_SUPERSEDED.fetch_add(1, Relaxed);
                    }
                }
                Shown::Kept if show_title_in_catch_up(drop_title_for_spacing(), w.at, now, self.last_shown, w.step) => {
                    if now > w.at {
                        LATE.fetch_add(1, Relaxed);
                        larp_core::diag::add(larp_core::diag::C::GenLate, 1);
                    }
                    kept_shown_at = self.show(host, Shown::Kept, Some(w.at));
                }
                Shown::Kept => {
                    KEPT_DROPPED.fetch_add(1, Relaxed);
                    larp_core::diag::add(larp_core::diag::C::GenKeptDropped, 1);
                }
            }
        }
        kept_shown_at
    }

    /// Puts `waiting` in, a title frame's pictures at most: anything
    /// already waiting is let go first (there should be nothing, catch-up
    /// having drained it), so the queue never holds more than one title
    /// frame and the latency it can add stays within one step.
    fn enqueue(&mut self, waiting: Vec<Waiting>) {
        if !self.waiting.is_empty() {
            // Generated only for gen_dropped; kept apart (diag.rs).
            let generated = self
                .waiting
                .iter()
                .filter(|w| matches!(w.shown, Shown::Generated(_)))
                .count() as u64;
            larp_core::diag::add(larp_core::diag::C::GenDropped, generated);
            larp_core::diag::add(larp_core::diag::C::GenKeptDropped, self.waiting.len() as u64 - generated);
            KEPT_DROPPED.fetch_add(self.waiting.len() as u64 - generated, Relaxed);
            DROPPED.fetch_add(generated, Relaxed);
            DROPPED_SUPERSEDED.fetch_add(generated, Relaxed);
            self.waiting.clear();
        }
        self.waiting.extend(waiting.into_iter().take(MOST_GENERATED as usize + 1));
    }
}

impl Showing {
    /// Lets go of everything that waits, counted by why: the next picture
    /// is the caller's own present of the title's frame, at once, so
    /// showing the kept picture here would bunch it against that present
    /// with no schedule after it to space from.
    fn let_go(&mut self) {
        let now = Instant::now();
        for w in std::mem::take(&mut self.waiting) {
            match w.shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                    larp_core::diag::add(larp_core::diag::C::GenDropped, 1);
                    if generated_missed(w.at, now, w.step) {
                        DROPPED_OVERDUE.fetch_add(1, Relaxed);
                    } else {
                        DROPPED_SUPERSEDED.fetch_add(1, Relaxed);
                    }
                }
                Shown::Kept => {
                    KEPT_DROPPED.fetch_add(1, Relaxed);
                    larp_core::diag::add(larp_core::diag::C::GenKeptDropped, 1);
                }
            }
        }
    }
}

/// Before bypass/disable, drain the previous real title picture unless dropping it
/// for spacing was explicitly requested. Never present it after its source is overwritten.
fn finish_previous_title(host: &Host) {
    if let Some(showing) = held(&SHOWING).as_mut() {
        if drop_title_for_spacing() {
            showing.let_go();
        } else {
            // Flush the last genuine picture before bypass/disable reuses its surface.
            let _ = showing.catch_up(host);
        }
    }
}

/// Catches up with what waits to be shown ([`Showing::catch_up`]), under
/// [`SHOWING`] alone. Called with [`PRESENTING`] held, before a
/// generation list is submitted (so every show of the last frame's
/// pictures is submitted before the generation that overwrites them) and
/// before a frame is presented as it is.
fn catch_up_showing(host: &Host) -> Option<Instant> {
    held(&SHOWING).as_mut().and_then(|showing| showing.catch_up(host))
}

/// Everything the generating side has, under one lock: only the thread
/// that presents the title's frames takes it ([`pacer`] shows under
/// [`SHOWING`] instead).
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    lists: OwnLists,
    pictures: Option<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, lists used
// by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            lists: OwnLists::new(host)?,
            pictures: None,
            feature: None,
            refused: None,
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
        })
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures.as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.lists.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes the feature `made` names (NGX's on `list`).
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        Generator::Fsr => match crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags) {
            Ok(context) => Some(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "FSR frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
    };
    memory("right after the frame generation feature is made");
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Mvfg(context) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            card_memory_mb = context.memory / (1 << 20),
            "MVFG frame generation: context made"
        ),
        Of::Fsr(context) => {
            *held(&FSR_RUNS) = Some(context.provider.clone());
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "FSR frame generation: context made"
            );
        }
    }
    Some(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = format_args!("{result:#x}"), "DLSS frame generation: no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = format_args!("{result:#x}"),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    /// The colour without the interface (`crate::hudless`), read as
    /// `DLSSG.HUDLess`; none: the input stays empty.
    hudless: Option<&'a ID3D12Resource>,
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let identity = single(&[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    let [right, up, forward, at] = view.axes();
    let (width, height) = (inputs.render[0].max(1) as f32, inputs.render[1].max(1) as f32);
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    // The upscaler's jitter is in render pixels; in clip space as the title
    // gives it to its shaders: twice it, with y down, over the size.
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    map.set_f32(c"DLSSG.MvecScaleX", scale(inputs.vectors_scale[0]));
    map.set_f32(c"DLSSG.MvecScaleY", scale(inputs.vectors_scale[1]));
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(c"DLSSG.ColorBuffersHDR", u32::from(e.pictures.made_for.2 == DXGI_FORMAT_R16G16B16A16_FLOAT.0));
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", u32::from(e.reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
        disclose_change("a generator was given up; takes effect at the title's next present");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    held(&PENDING).clear();
    PENDING_ANY.store(false, Relaxed);
    *held(&SUBMITTED) = None;
    *held(&COPIES) = None;
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.take() {
            // What waits is let go (the caller presents this frame at
            // once); then nothing of ours runs when all of it is released.
            finish_previous_title(host);
            if let Some(showing) = held(&SHOWING).take() {
                showing.lists.wait();
            }
            p.lists.wait();
        }
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        disclose_change("taken at this present");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            let Some(lists) = OwnLists::new(host) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            *held(&SHOWING) = Some(Showing {
                lists,
                swap_chain: swap_chain.clone(),
                window,
                pictures: None,
                waiting: VecDeque::new(),
                last_shown: None,
            });
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    disclose_change("taken at this present");
    wanted
}

/// Shows the title's own picture from ours, or queues it a step after
/// the last picture shown where showing it at once would bunch against
/// that picture (a generation that failed right after a catch-up show).
fn show_kept_spaced(host: &Host, step: Duration) {
    let queued = {
        let mut showing = held(&SHOWING);
        let Some(showing) = showing.as_mut() else { return };
        match kept_spaced_at(Instant::now(), showing.last_shown, step) {
            Some(at) => {
                showing.enqueue(vec![Waiting { at, shown: Shown::Kept, step }]);
                true
            }
            None => {
                showing.show(host, Shown::Kept, None);
                false
            }
        }
    };
    if queued {
        WAITING.notify_one();
    }
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    // The frame's colour without the interface: this present's texture joins the
    // ring of textures the title presents, and the first copy submitted for it
    // since its last present, if any, is it (`crate::hudless`). Consumed
    // here whether or not this frame is generated: a copy of an earlier
    // frame's composite is never taken for a later one's.
    let hudless = crate::hudless::presented(&shown.texture);
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let target = wanted();
    if target.1 == 0 && generated_each() == 0 {
        // Off, and nothing of ours is left.
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is not caught up with yet: the pacer may still
    // show it, in the window as it was when it was made, while this
    // frame's generation is recorded (feature creation included) under
    // [`PRESENTING`] alone. Catch-up happens before that generation is
    // submitted, or before this frame is presented as it is, so no show
    // of the last frame's pictures is submitted after the generation
    // that overwrites them.
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        p.interval = smoothed_interval(p.interval, p.step);
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is. What waited is let
    // go first, so nothing of ours is shown after, or bunched against,
    // the caller's present of this frame.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        finish_previous_title(host);
        counter.fetch_add(1, Relaxed);
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: inputs.render,
        flags: match generator {
            Generator::Dlss | Generator::Mvfg => 0,
            Generator::Fsr => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let earlier = p.earlier.unwrap_or(view);
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let hudless = if over.is_empty() { hudless } else { None };
    let mut mvfg_retired = Vec::new();
    let recorded = p.lists.record(host, |list| {
        if feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface, read by the evaluation
                // (ours, a copy's destination at rest).
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                match &feature.of {
                    Of::Ngx(ngx) => {
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier: single(&view.clip_to_clip_of(&earlier)),
                            earlier_to_clip: single(&earlier.clip_to_clip_of(&view)),
                            reset,
                            count: each,
                            hudless: hudless.as_ref(),
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                failure = Some(format!("an evaluation returned {result:#x}"));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: &pictures.kept,
                            output: &pictures.generated[0],
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: hudless.as_ref(),
                        };
                        failure = context.generate(list, &frame).err();
                    }
                    Of::Mvfg(context) => {
                        let frame = crate::mvfg::Frame {
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: &pictures.kept,
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: inputs.render,
                            vectors_size: inputs.vectors_size,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        failure = context.generate(list, &frame, &mut mvfg_retired).err();
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    // What waited is caught up with now, and the showing side pointed at
    // this frame's pictures and window, before the generation is
    // submitted: every show of the last frame's pictures is then ahead
    // of it on the graphics queue, and the pacer was free to show them
    // while the generation was recorded above.
    let kept_shown_at = {
        let mut showing = held(&SHOWING);
        let kept_shown_at = showing.as_mut().and_then(|showing| showing.catch_up(host));
        if let Some(showing) = showing.as_mut() {
            showing.swap_chain = p.swap_chain.clone();
            showing.window = p.window;
            // The pictures replaced may still be read by a show just
            // submitted: kept until the showing fence passes it, not the
            // generation fence (which the show is ahead of).
            if let Some(old) = showing.pictures.replace(pictures.clone())
                && !Arc::ptr_eq(&old, &pictures)
            {
                showing.lists.retire(Box::new(old));
            }
        }
        kept_shown_at
    };
    let ran = recorded.is_some_and(|index| p.lists.submit(host, index));
    // What the list names, until it has run.
    p.lists.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone())));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.lists.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; GENERATOR_COUNT] = [const { AtomicBool::new(false) }; GENERATOR_COUNT];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once, spaced
        // from the last picture shown where that is very recent.
        p.anew = true;
        p.earlier = None;
        show_kept_spaced(host, step_for(p.interval, each));
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // Under AMD's swap chain (`crate::fsrfg::proxy`) FSR's frame is
    // generated and shown by it, paced by its own thread: the title's own
    // picture is presented now and nothing waits for the pacer.
    if generator == Generator::Fsr && crate::fsrfg::proxy() {
        if let Some(showing) = held(&SHOWING).as_mut() {
            showing.show(host, Shown::Kept, None);
        }
        return true;
    }
    // The first generated frame now, the schedule anchored at its present
    // return, and the others and the title's own at even steps after it;
    // or all of them waiting a step apart where the first would bunch
    // against the picture shown before it ([`first_picture`]). Deadlines
    // are re-anchored every title frame, from this frame's interval.
    let step = step_for(p.interval, each);
    {
        let mut showing = held(&SHOWING);
        if let Some(showing) = showing.as_mut() {
            match first_picture(Instant::now(), showing.last_shown, kept_shown_at, step) {
                FirstPicture::Now => match showing.show(host, Shown::Generated(0), None) {
                    Some(anchor) => showing.enqueue(waiting_after(anchor, step, each)),
                    // It did not show: let the pacer try the whole frame
                    // a step apart rather than bunching it here.
                    None => showing.enqueue(waiting_from(Instant::now() + step, step, each)),
                },
                FirstPicture::At(first) => showing.enqueue(waiting_from(first, step, each)),
            }
        }
    }
    drop(presenting);
    WAITING.notify_one();
    true
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    {
        let mut showing = held(&SHOWING);
        if let Some(showing) = showing.as_mut() {
            let generated = showing
                .waiting
                .iter()
                .filter(|w| matches!(w.shown, Shown::Generated(_)))
                .count() as u64;
            larp_core::diag::add(larp_core::diag::C::GenDropped, generated);
            larp_core::diag::add(larp_core::diag::C::GenKeptDropped, showing.waiting.len() as u64 - generated);
            KEPT_DROPPED.fetch_add(showing.waiting.len() as u64 - generated, Relaxed);
            DROPPED.fetch_add(generated, Relaxed);
            DROPPED_RESIZE.fetch_add(generated, Relaxed);
            showing.waiting.clear();
            showing.lists.wait();
        }
    }
    p.anew = true;
    p.earlier = None;
    p.lists.wait();
}

/// Monotonic event counters may have multiple independent reporting windows.
fn delta(counter: &AtomicU64, cursor: &AtomicU64) -> u64 {
    let now = counter.load(Relaxed);
    now.saturating_sub(cursor.fetch_max(now, Relaxed))
}

/// The times between the pictures frame generation puts on the screen
/// (generated and the title's own, each where its Present returned), logged
/// every 5 s while it runs: how evenly they reach the screen, which the
/// title's own present times do not say. With them, of the title's frames
/// its own picture shown late (the next one was there) and the generated
/// pictures let go.
fn shown_pacing() {
    struct Pacing {
        last: Option<Instant>,
        logged: Instant,
        intervals: Vec<u32>,
        /// Pictures shown since the last line, and intervals left out of
        /// the pacing figures as pauses: the rate is the count over the
        /// wall time, never the kept intervals over it (which understated
        /// it by every pause and by the first picture).
        shown: u64,
        pauses: u32,
    }
    static SHOWN: Mutex<Option<Pacing>> = Mutex::new(None);
    static LATE_LOGGED: AtomicU64 = AtomicU64::new(0);
    static DROPPED_LOGGED: AtomicU64 = AtomicU64::new(0);
    static OVERDUE_LOGGED: AtomicU64 = AtomicU64::new(0);
    static SUPERSEDED_LOGGED: AtomicU64 = AtomicU64::new(0);
    static KEPT_DROPPED_LOGGED: AtomicU64 = AtomicU64::new(0);
    static DEADLINE_SHOWS_LOGGED: AtomicU64 = AtomicU64::new(0);
    static DEADLINE_LATE_LOGGED: AtomicU64 = AtomicU64::new(0);
    let now = Instant::now();
    let mut held = held(&SHOWN);
    let s = held.get_or_insert_with(|| Pacing {
        last: None,
        logged: now,
        intervals: Vec::new(),
        shown: 0,
        pauses: 0,
    });
    if let Some(last) = s.last.replace(now) {
        // A pause (a menu, a loading screen) is not a step between
        // pictures: counted and printed, left out of the percentiles.
        match interval_us(last, now) {
            Some(us) => s.intervals.push(us),
            None => s.pauses += 1,
        }
    }
    s.shown += 1;
    // Counters are taken only when the line prints, so a suppressed
    // line (too soon, or too few intervals) resets nothing.
    if now.duration_since(s.logged) < Duration::from_secs(5) || s.intervals.len() < 2 {
        return;
    }
    let seconds = now.duration_since(s.logged).as_secs_f64();
    s.logged = now;
    let mut times = std::mem::take(&mut s.intervals);
    let (shown, pauses) = (std::mem::take(&mut s.shown), std::mem::take(&mut s.pauses));
    drop(held);
    times.sort_unstable();
    let at = |share: f64| percentile_ms(&times, share);
    let under = count_under(&times, 8);
    let over = count_over(&times, 25);

    let deadline_shows = delta(&DEADLINE_SHOWS, &DEADLINE_SHOWS_LOGGED);
    let deadline_late_ms = delta(&DEADLINE_LATE_US, &DEADLINE_LATE_LOGGED) as f64 / 1e3;
    let share = |count: usize| share_percent(count, times.len());
    tracing::info!(
        "frame generation: shown pictures (generated and the title's own, not title fps) {:.1} a second; \
         between them shortest {:.1} ms, median {:.1}, 95th percentile {:.1}, longest {:.1}; {} of {} under \
         8 ms ({:.1}%), {} over 25 ms ({:.1}%), {} pauses of 250 ms or more left out; {} of the title's own \
         shown late, {} title pictures let go; {} generated let go ({} overdue, {} superseded); {} pictures that \
         waited shown {:.2} ms after their deadline on average, {:.1} ms at the latest",
        shown as f64 / seconds,
        at(0.0),
        at(0.5),
        at(0.95),
        at(1.0),
        under,
        times.len(),
        share(under),
        over,
        share(over),
        pauses,
        delta(&LATE, &LATE_LOGGED),
        delta(&KEPT_DROPPED, &KEPT_DROPPED_LOGGED),
        delta(&DROPPED, &DROPPED_LOGGED),
        delta(&DROPPED_OVERDUE, &OVERDUE_LOGGED),
        delta(&DROPPED_SUPERSEDED, &SUPERSEDED_LOGGED),
        deadline_shows,
        if deadline_shows > 0 { deadline_late_ms / deadline_shows as f64 } else { 0.0 },
        DEADLINE_LATE_MAX_US.swap(0, Relaxed) as f64 / 1e3,
    );
}

/// The thread that shows the pictures that wait, each at its deadline,
/// under [`SHOWING`] alone: generation recording and feature creation on
/// the title's present thread never block it, and its shows never block
/// them. A generated picture more than half a step overdue is let go
/// ([`generated_missed`]) rather than shown in a bunch; the title's own
/// picture is shown however late, counted, and the next title frame
/// re-anchors from it. One mostly-sleeping thread, raised one step above
/// normal within the thread budget ([`crate::threadpol`]) unless that
/// policy is off, so a deadline wake is not queued behind background
/// work on a small host; never highest or time-critical.
fn pacer() {
    crate::host::frame_thread();
    if crate::threadpol::policy_name() != "off" {
        crate::threadpol::raise(crate::threadpol::own_handle(), true);
    }
    let Some(host) = crate::host::host() else { return };
    let mut showing = held(&SHOWING);
    loop {
        let due = showing.as_ref().and_then(|showing| showing.waiting.front().map(|w| w.at));
        showing = match due {
            None => WAITING.wait(showing).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    WAITING.wait_timeout(showing, at - now).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    if let Some(showing) = showing.as_mut()
                        && let Some(w) = showing.waiting.pop_front()
                    {
                        if matches!(w.shown, Shown::Generated(_)) && generated_missed(w.at, now, w.step) {
                            DROPPED.fetch_add(1, Relaxed);
                            larp_core::diag::add(larp_core::diag::C::GenDropped, 1);
                            DROPPED_OVERDUE.fetch_add(1, Relaxed);
                        } else {
                            if w.shown == Shown::Kept && now > w.at {
                                LATE.fetch_add(1, Relaxed);
                                larp_core::diag::add(larp_core::diag::C::GenLate, 1);
                            }
                            let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                            showing.show(host, w.shown, Some(w.at));
                        }
                    }
                    showing
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    static SHARED_LOGGED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS, {:.1} by FSR and {:.1} by MVFG, {:.1} \
         presented by it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented \
         as they are for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with \
         DLSS, {:.2} with FSR and {:.2} with MVFG (generation, feature or list), {:.2} resets, {:.2} of its own \
         pictures shown late (the next frame was there), {:.2} of its own let go, {:.2} generated \
         pictures let go ({:.2} overdue, {:.2} superseded, {:.2} for a resize); {} inputs of lists never \
         submitted; since the start {} DLSS features, {} FSR contexts and {} MVFG contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(take(&GENERATED[mvfg])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&FAILED[mvfg]) / frames,
        take(&RESETS) / frames,
        delta(&LATE, &SHARED_LOGGED[0]) as f64 / frames,
        delta(&KEPT_DROPPED, &SHARED_LOGGED[1]) as f64 / frames,
        delta(&DROPPED, &SHARED_LOGGED[2]) as f64 / frames,
        delta(&DROPPED_OVERDUE, &SHARED_LOGGED[3]) as f64 / frames,
        delta(&DROPPED_SUPERSEDED, &SHARED_LOGGED[4]) as f64 / frames,
        take(&DROPPED_RESIZE) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        FEATURES[mvfg].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_generator_falls_through_to_mvfg() {
        assert_eq!(default_generator(|_| true), Generator::Dlss);
        assert_eq!(default_generator(|g| g != Generator::Dlss), Generator::Fsr);
        // Neither vendor generator can work (the RDNA1 case): MVFG, not none.
        assert_eq!(default_generator(|g| g == Generator::Mvfg), Generator::Mvfg);
        assert_eq!(default_generator(|_| false), Generator::Dlss);
    }

    #[test]
    fn an_explicit_generator_is_honoured_and_the_default_ends_at_mvfg() {
        // Explicit: returned even where it cannot generate (status says why).
        assert_eq!(pick_generator(1, |_| false), Generator::Dlss);
        assert_eq!(pick_generator(2, |_| false), Generator::Fsr);
        assert_eq!(pick_generator(3, |_| false), Generator::Mvfg);
        // Default (0 or anything else): DLSS -> FSR -> MVFG last.
        assert_eq!(pick_generator(0, |g| g == Generator::Mvfg), Generator::Mvfg);
        assert_eq!(pick_generator(0, |g| g != Generator::Dlss), Generator::Fsr);
        assert_eq!(pick_generator(9, |_| true), Generator::Dlss);
    }
}

#[cfg(test)]
mod disclosure_tests {
    use super::{Disclosure, Generator, disclosure_for};

    fn offers(
        dlss: Result<u32, &str>,
        fsr: Result<u32, &str>,
        mvfg: Result<u32, &str>,
    ) -> [Result<u32, String>; 3] {
        [dlss, fsr, mvfg].map(|r| r.map_err(str::to_owned))
    }

    #[test]
    fn fsr_4x_clamped_to_2x_is_disclosed_with_reason() {
        // The log evidence: FSR asked for 4x silently ran 2x (FSR makes
        // one generated frame to each of the title's).
        let d: Disclosure = disclosure_for(
            Some(Generator::Fsr),
            3,
            Generator::Fsr,
            &offers(Err("not available"), Ok(1), Ok(3)),
            None,
        );
        assert_eq!(d.requested, "FSR 4x");
        assert_eq!(d.effective, "FSR 2x");
        assert!(
            d.reason
                .as_deref()
                .is_some_and(|r| r.contains("at most 2x") && r.contains("clamped to 2x")),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn default_dlss_absent_falls_back_to_fsr_with_reason() {
        // DLSS frame generation absent (every RDNA1 log): the default
        // runs FSR, and the line says why, not just that FSR runs.
        let d = disclosure_for(
            None,
            1,
            Generator::Fsr,
            &offers(Err("FrameGeneration.Available None"), Ok(1), Ok(3)),
            None,
        );
        assert_eq!(d.requested, "default (DLSS else FSR else MVFG) 2x");
        assert_eq!(d.effective, "FSR 2x");
        assert!(
            d.reason.as_deref().is_some_and(
                |r| r.contains("DLSS not available") && r.contains("falls back to FSR")
            ),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn default_dlss_and_fsr_absent_falls_back_to_mvfg_citing_both() {
        // Neither vendor generator can work (the RDNA1 case): the
        // default ends at MVFG, and the reason cites DLSS and FSR.
        let d = disclosure_for(
            None,
            2,
            Generator::Mvfg,
            &offers(Err("no NGX"), Err("no runtime"), Ok(3)),
            None,
        );
        assert_eq!(d.requested, "default (DLSS else FSR else MVFG) 3x");
        assert_eq!(d.effective, "MVFG 3x");
        assert!(
            d.reason.as_deref().is_some_and(|r| {
                r.contains("DLSS not available")
                    && r.contains("FSR not available")
                    && r.contains("falls back to MVFG")
            }),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn named_dlss_absent_is_off_with_no_substitute() {
        let d = disclosure_for(
            Some(Generator::Dlss),
            1,
            Generator::Dlss,
            &offers(Err("no NGX"), Ok(1), Ok(3)),
            None,
        );
        assert_eq!(d.requested, "DLSS 2x");
        assert_eq!(d.effective, "off");
        assert!(
            d.reason
                .as_deref()
                .is_some_and(|r| r.contains("no substitute")),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn default_with_nothing_available_names_all_three() {
        let d = disclosure_for(
            None,
            2,
            Generator::Dlss,
            &offers(Err("no NGX"), Err("no runtime"), Err("no upscaler")),
            None,
        );
        assert_eq!(d.effective, "off");
        assert!(
            d.reason
                .as_deref()
                .is_some_and(|r| r.contains("DLSS: no NGX") && r.contains("FSR: no runtime") && r.contains("MVFG: no upscaler")),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn launcher_remap_is_disclosed_against_the_original_choice() {
        // The launcher wrote FSR 2x for a DLSS 2x choice on a non-NVIDIA
        // card; the game request alone would show no fallback.
        let d = disclosure_for(
            Some(Generator::Fsr),
            1,
            Generator::Fsr,
            &offers(Err("not available"), Ok(1), Ok(3)),
            Some("dlss 2x"),
        );
        assert_eq!(d.requested, "DLSS 2x");
        assert_eq!(d.effective, "FSR 2x");
        assert!(
            d.reason
                .as_deref()
                .is_some_and(|r| r.contains("launcher choice 'dlss 2x' was remapped")),
            "{:?}",
            d.reason
        );
    }

    #[test]
    fn what_was_asked_for_running_is_no_fallback() {
        let d = disclosure_for(
            Some(Generator::Mvfg),
            3,
            Generator::Mvfg,
            &offers(Err("not available"), Ok(1), Ok(3)),
            None,
        );
        assert_eq!(
            (
                d.requested.as_str(),
                d.effective.as_str(),
                d.reason.as_deref()
            ),
            ("MVFG 4x", "MVFG 4x", None)
        );
        let off = disclosure_for(None, 0, Generator::Dlss, &offers(Ok(3), Ok(1), Ok(3)), None);
        assert_eq!(
            (
                off.requested.as_str(),
                off.effective.as_str(),
                off.reason.as_deref()
            ),
            ("off", "off", None)
        );
    }
}
