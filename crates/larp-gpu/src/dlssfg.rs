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
//! generated on a list of ours and the first is shown at once, unless pictures of
//! the frame before still wait; the others and the title's own picture, kept in a
//! texture of ours, are shown at even steps from when the card has made the first,
//! by a thread of ours ([`pacer`], [`fgpace`]).
//! The title's present call never waits for any of it. The pictures go through
//! the title's graphics queue, and those that still wait at its next present are
//! shown out there. With `LARP_FG_PRESENT_QUEUE=1` the title's work on the card
//! does not wait for them either: they are put into the swap chain's buffers on a
//! queue of their own ([`crate::presentqueue`]), and what they are read from is
//! there twice ([`Presenting::pictures_for`]), so that the next frame's
//! generation does not wait for the last one's pictures to be shown, and so that
//! with the card behind they are shown at their time though the title has
//! presented its next frame, or two.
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
//! what still waits to be shown, which is shown out there:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation. If the card has not run our
//!   lists by then, all of it stays until it has ([`release_parked`]);
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew;
//! - the title makes its targets again (a graphics change): off at the start
//!   of its frame reset, on its own thread, and on again about a second of
//!   presents after ([`frame_reset`]).
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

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
use crate::fgclock::{Clock, What};
use crate::fgdrain::{self, Drained};
use crate::fgpace::{self, Due, Next, PAUSE, Shown};
use crate::host::{Host, HostList, transition};
use crate::object::This;
use crate::presentqueue::{self, PresentQueue};

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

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

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]).
    Mvfg,
}

impl Generator {
    const ALL: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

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
/// generate ([`status`] says why; an explicit choice is never switched silently); the default falls DLSS -> FSR -> MVFG.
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
/// the disclosure the log and the settings menu share, so a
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

/// Set when the asks change after startup: the launcher's original
/// choice no longer describes what was asked for, so it stops being
/// disclosed against the new ask.
static LAUNCHER_STALE: AtomicBool = AtomicBool::new(false);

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

/// The disclosure for the asks and offers as they stand now.
fn current_disclosure() -> Disclosure {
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
    // (Intel's swap chain says for itself what it generates.)
    if crate::xefg::on() || OFFERED.iter().any(|offered| offered.get().is_none()) {
        return;
    }
    let line = current_disclosure().line();
    let mut last = held(&LAST_DISCLOSED);
    if last.as_deref() != Some(line.as_str()) {
        tracing::info!("{line} ({context})");
        *last = Some(line);
    }
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    let count = count.min(MOST_GENERATED);
    if ASKED.swap(count, Relaxed) != count && held(&LAST_DISCLOSED).is_some() {
        LAUNCHER_STALE.store(true, Relaxed);
    }
    disclose_change("asked for now; from the title's next present");
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 MVFG; `None`: the default, DLSS where it
/// can generate, else FSR, else MVFG), from any thread at any time; taken at the
/// title's next present.
pub fn ask_generator(which: Option<u32>) {
    let which = match which {
        Some(n @ 1..=3) => n,
        _ => 0,
    };
    if ASKED_GENERATOR.swap(which, Relaxed) != which && held(&LAST_DISCLOSED).is_some() {
        LAUNCHER_STALE.store(true, Relaxed);
    }
    disclose_change("asked for now; from the title's next present");
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    // Intel's swap chain generates in this run (`crate::xefg`, chosen in the launcher at the start): the F10 entries
    // for frame generation wait until a run without it.
    if crate::xefg::presents() {
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen in the launcher); these entries count in a run without it.")
            }
            None => "Intel XeSS frame generation is on (chosen in the launcher), waiting for the upscaler's frames; these entries count in a run without it.".to_owned(),
        };
    }
    // What was asked for against what generates, where they differ.
    let differs = || {
        let d = current_disclosure();
        d.reason.map(|why| larp_core::i18n::format("status.fg_fallback", &[&d.requested, &d.effective, &why]))
    };
    let asked = asked();
    if asked == 0 {
        // (The launcher's choice may have been written as off.)
        return launcher_choice().and_then(|_| differs()).unwrap_or_default();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return larp_core::i18n::format("status.not_there", &[&why]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return larp_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    if crate::fgcommit::off() {
        return larp_core::i18n::text("status.fg_no_memory").to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        larp_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => larp_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Fsr => larp_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
            Generator::Mvfg => larp_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
        }
    };
    if let Some(note) = differs() {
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

/// The pictures shown to each present of the title's by what is asked for now:
/// its own and those generated to it.
pub(crate) fn pictures_a_present() -> u32 {
    wanted().1 + 1
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`] and [`turn_off`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The title's presents still to pass after its last frame reset before
/// frames are generated again ([`frame_reset`]; 0: none).
static HOLD: AtomicU32 = AtomicU32::new(0);
/// The presents after a frame reset without generation: about a second, in
/// which the title makes its new targets and the last of the old ones go.
const HOLD_PRESENTS: u32 = 30;

/// Counts a present of the title's against `hold`; whether it is held.
fn holds(hold: &AtomicU32) -> bool {
    hold.fetch_update(Relaxed, Relaxed, |left| left.checked_sub(1)).is_ok()
}

/// For card tests: a generator that offers one frame, none of whose code runs
/// as no present has inputs.
#[cfg(test)]
pub(crate) fn offer_for_test() {
    let _ = OFFERED[Generator::Fsr.index()].set(Ok(1));
    ask_generator(Some(2));
}

/// The title's frame reset begins, whichever setting asked for it
/// (`crate::dlss::resetting`): it makes its targets again, and presents
/// nothing until they are there. What frame generation holds on the card
/// (its feature, pictures and copies) goes first, so that it does not lie
/// beside both sets of targets, and frames are generated again
/// [`HOLD_PRESENTS`] presents after. Intel's swap chain ([`crate::xefg`])
/// keeps what it has.
///
/// This is the title's render thread, which its update thread waits for: it
/// does not wait for ever for a thread that shows a picture and may itself
/// stand still. After [`RESET_WAIT`] the next present turns it off (the hold).
pub(crate) fn frame_reset() {
    if asked() == 0 {
        return;
    }
    // Before the lock: a present that waits for it finds the hold.
    HOLD.store(HOLD_PRESENTS, Relaxed);
    let Some(mut presenting) = held_within(&PRESENTING, RESET_WAIT) else {
        tracing::warn!("frame generation: still showing a picture as the title makes its targets again; off at its next present");
        return;
    };
    if generated_each() != 0
        && let Some(host) = crate::host::host()
    {
        turn_off(&mut presenting, host);
        tracing::info!("frame generation: off while the title makes its targets again; back {HOLD_PRESENTS} presents after");
    }
}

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

/// How long the title's frame reset waits for a picture being shown.
const RESET_WAIT: Duration = Duration::from_millis(500);

/// [`held`], or `None` where another thread still has it after `most`.
fn held_within<T>(mutex: &Mutex<T>, most: Duration) -> Option<MutexGuard<'_, T>> {
    let start = Instant::now();
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if start.elapsed() >= most => return None,
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_micros(200)),
        }
    }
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
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    if !crate::xefg::on() {
        let line = current_disclosure().line();
        *held(&LAST_DISCLOSED) = Some(line.clone());
        lines.push(line);
    }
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
static GENERATED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Why they were let go: another one was due, the next frame was there, the
/// swap chain's buffers were made again.
const OVERDUE: usize = 0;
const OVERTAKEN: usize = 1;
const RESIZED: usize = 2;
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// FSR generations the car fix ([`crate::fgcar`]) was on for, without its mask.
static NO_CAR_MASK: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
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

/// Our lists on one queue.
struct Lane {
    fence: ID3D12Fence,
    /// The value signalled behind the last of them.
    sent: u64,
    lists: Vec<OwnList>,
    /// Things they name, each until the fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The value a wait gave up on ([`fgdrain::wait`]).
    gave_up: Option<u64>,
}

/// A frame's pictures, and the value given back once the presents' queue has read
/// them for the last time ([`PresentQueue::give_back`]; 0: not shown from it).
struct Set {
    pictures: Arc<Pictures>,
    free_at: u64,
}

/// What a frame that waits in the line is shown from.
#[derive(Clone)]
struct Source {
    pictures: Arc<Pictures>,
    free_at: u64,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    /// The lists on the graphics queue: those that generate, and with no queue
    /// for the presents the pictures' too.
    makes: Lane,
    /// The lists on that queue, if there is one.
    shows: Option<Lane>,
    /// The pictures of the last frame and, with a queue for the presents, of the
    /// one before ([`Presenting::pictures_for`]).
    sets: [Option<Set>; 2],
    /// Which of them is the last frame's.
    at: usize,
    clock: Option<Clock>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// The frames whose pictures are still to show.
    line: fgpace::Line<Source>,
    /// The title's last present.
    last: Option<Instant>,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// The player's car's marks for FSR frame generation ([`crate::fgcar`]).
    car: Option<crate::fgcar::mask::Mask>,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Frame generation went off while lists of ours had not run: the presenting side
/// is still in [`PRESENTING`], with all they name ([`release_parked`]).
static PARKED: AtomicBool = AtomicBool::new(false);

/// Of the frames whose pictures were timed from the first one made: how long
/// after the title's present that was (on the graphics queue the most waited for,
/// if less), their count, and how many had it later than that.
static MADE_US: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
static MADE_LATER: AtomicU64 = AtomicU64::new(0);
/// The title's own pictures shown at their time: their count, and how long after it
/// we sent them, summed and the longest.
static OWN: AtomicU64 = AtomicU64::new(0);
static OWN_AFTER_US: AtomicU64 = AtomicU64::new(0);
static OWN_AFTER_MOST_US: AtomicU64 = AtomicU64::new(0);
/// First generated pictures held, though made, for their distance from the one before.
static SPACED: AtomicU64 = AtomicU64::new(0);

/// Told when [`Presenting::line`] gains a frame.
static WAITING: Condvar = Condvar::new();

/// The swap chain's Present calls: summed, and the longest.
static CALLED_US: AtomicU64 = AtomicU64::new(0);
static CALLED_MOST_US: AtomicU64 = AtomicU64::new(0);
/// The times the graphics queue was told to wait for a picture to be shown (with
/// the card far behind that is over when it comes to it).
static HELD_BACK: AtomicU64 = AtomicU64::new(0);

impl Lane {
    fn new(fence: ID3D12Fence) -> Lane {
        Lane { fence, sent: 0, lists: Vec::new(), retiring: Vec::new(), gave_up: None }
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), and runs it: on the graphics queue, or
    /// on the presents' (`to`) once the value given of another queue's fence is
    /// reached; our fence is signalled behind it. False if there was no list or
    /// it did not run.
    fn run(
        &mut self,
        host: &Host,
        to: Option<(&PresentQueue, (&ID3D12Fence, u64))>,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        if fgdrain::removed(finished) {
            // No list's memory can be used again, and AMD's and NVIDIA's code is not
            // called with a device that is gone.
            return false;
        }
        release_finished(&mut self.retiring, finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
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
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()?;
                match to {
                    Some((queue, after)) => queue.run(&own.list, after),
                    None => host.run_own(&own.list, &self.fence, self.sent + 1).map(|()| self.sent + 1),
                }
            })()
        };
        match ran {
            Ok(sent) => {
                self.sent = sent;
                own.sent = sent;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Waits until every list of ours has run, for `most` at the longest. Only
    /// [`Drained::Reached`] lets go what they name.
    fn wait(&mut self, most: Duration) -> Drained {
        let start = Instant::now();
        let fence = &self.fence;
        fgdrain::wait(
            self.sent,
            &mut self.gave_up,
            // SAFETY: our fence.
            || unsafe { fence.GetCompletedValue() },
            || {
                let more = start.elapsed() < most;
                // (Not before the first read.)
                if more && start.elapsed() > Duration::from_micros(50) {
                    std::thread::sleep(Duration::from_micros(200));
                }
                more
            },
        )
    }
}

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            makes: Lane::new(fence),
            shows: None,
            sets: [None, None],
            at: 0,
            clock: Clock::new(&host.device, host.graphics_queue()),
            feature: None,
            refused: None,
            line: fgpace::Line::new(),
            last: None,
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            car: None,
        })
    }

    /// The last frame's pictures, to be shown; the last of them is the title's own,
    /// and [`Presenting::show`] gives them back behind it. Whatever becomes of the
    /// frame, they are given back: the graphics queue may wait for it.
    fn source(&mut self) -> Option<Source> {
        let set = self.sets[self.at].as_mut()?;
        set.free_at = presentqueue::own().map_or(0, PresentQueue::take);
        Some(Source { pictures: set.pictures.clone(), free_at: set.free_at })
    }

    /// Whether the pictures that wait are paced by the card, past the title's next
    /// present too: with a queue for them.
    fn by_card(&self) -> bool {
        fgpace::from_made() && presentqueue::own().is_some()
    }

    /// Shows one of our pictures, and gives the frame's back behind its last.
    fn show(&mut self, host: &Host, due: &Due<Source>) {
        self.put(host, due);
        if due.shown == Shown::Kept
            && let Some(own) = presentqueue::own()
        {
            own.give_back(due.of.free_at);
        }
    }

    /// The title's own picture of its last frame now, with nothing before it.
    fn show_kept(&mut self, host: &Host) {
        let made_at = self.makes.sent;
        if let Some(of) = self.source() {
            self.show(host, &Due { shown: Shown::Kept, made_at, of });
        }
    }

    /// The title's own picture of its last frame with nothing before it, behind those
    /// that wait, and not right behind the last one shown ([`fgpace::Line::push_alone`]).
    fn queue_kept(&mut self, host: &Host, now: Instant, each: u32) {
        let made_at = self.makes.sent;
        if let Some(of) = self.source() {
            self.line.push_alone(made_at, now, each, of);
            self.show_due(host);
        }
    }

    /// Puts one of our pictures into the swap chain's buffer on a list of ours,
    /// with the planes over it, then presents it.
    fn put(&mut self, host: &Host, &Due { shown, made_at, of: Source { ref pictures, .. } }: &Due<Source>) {
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let own = presentqueue::own();
        if let Some(own) = own {
            self.shows.get_or_insert_with(|| Lane::new(own.fence.clone()));
        }
        let mut clock = self.clock.take();
        let mut stamp = None;
        let Presenting { makes, shows, .. } = self;
        // On the presents' queue behind the list that made the picture.
        let made = (makes.fence.clone(), made_at);
        let (lane, to) = match (shows, own) {
            (Some(shows), Some(own)) => (shows, Some((own, (&made.0, made.1)))),
            _ => (makes, None),
        };
        let ran = lane.run(host, to, |list| {
            stamp = clock.as_mut().and_then(|clock| clock.start(list));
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
                if !whole || (!amd_ui && !pictures.over.is_empty()) {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    if !amd_ui {
                        for (plane, viewed) in &pictures.over {
                            crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                        }
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
            if let Some(clock) = &clock {
                clock.end(list, stamp);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            lane.retire(Box::new(panel));
        }
        if ran {
            // (They may have been made again for another size or count meanwhile.)
            lane.retire(Box::new(pictures.clone()));
            if let Some(clock) = &mut clock {
                clock.sent(stamp, What::Shown { first: shown == Shown::Generated(0) }, &lane.fence, lane.sent);
            }
        }
        self.clock = clock;
        if ran {
            self.present();
        }
    }

    fn present(&mut self) {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let _noted = crate::stall::doing(crate::stall::Doing::Present, 0);
        let called = Instant::now();
        // SAFETY: our swap chain, whose current buffer a list on its queue writes.
        crate::host::presented(unsafe { self.swap_chain.Present(0, crate::host::present_flags()) });
        let us = called.elapsed().as_micros() as u64;
        CALLED_US.fetch_add(us, Relaxed);
        CALLED_MOST_US.fetch_max(us, Relaxed);
        PRESENTED.fetch_add(1, Relaxed);
        if let Some(clock) = &mut self.clock {
            shown_pacing(clock);
        }
    }

    /// The oldest frame that waits is shown out: its generated pictures are let go
    /// and the title's own is shown now. False: none waits.
    fn show_out(&mut self, host: &Host) -> bool {
        let Some(due) = self.line.out(Instant::now()) else { return false };
        self.show(host, &due);
        self.tally();
        true
    }

    /// Shows out all that wait.
    fn catch_up(&mut self, host: &Host) {
        while self.show_out(host) {}
        self.line.broken();
    }

    /// What the line has to say goes into the counts.
    fn tally(&mut self) {
        let told = std::mem::take(&mut self.line.told);
        MADE.fetch_add(told.made, Relaxed);
        MADE_US.fetch_add(told.made_after.as_micros() as u64, Relaxed);
        MADE_LATER.fetch_add(told.made_later, Relaxed);
        LATE.fetch_add(told.late, Relaxed);
        OWN.fetch_add(told.own, Relaxed);
        OWN_AFTER_US.fetch_add(told.own_after.as_micros() as u64, Relaxed);
        OWN_AFTER_MOST_US.fetch_max(told.own_after_most.as_micros() as u64, Relaxed);
        SPACED.fetch_add(told.spaced, Relaxed);
        DROPPED[OVERDUE].fetch_add(told.overdue, Relaxed);
        DROPPED[OVERTAKEN].fetch_add(told.overtaken, Relaxed);
    }

    /// Shows what is due; how long nothing more is (`None`: until a frame comes).
    fn show_due(&mut self, host: &Host) -> Option<Duration> {
        loop {
            // SAFETY: our fence. (All reached on a removed device: nothing is shown then.)
            let done = unsafe { self.makes.fence.GetCompletedValue() };
            let next = self.line.next(Instant::now(), self.by_card(), |value| done >= value);
            self.tally();
            match next {
                Next::Show(due) => self.show(host, &due),
                Next::In(time) => return Some(time),
                Next::Idle => return None,
            }
        }
    }

    /// Waits until every list of ours has run, for `most` at the longest. Only
    /// [`Drained::Reached`] lets go what they name.
    fn wait(&mut self, most: Duration) -> Drained {
        let start = Instant::now();
        let mut ended = self.makes.wait(most);
        if let Some(shows) = &mut self.shows
            && ended == Drained::Reached
        {
            ended = shows.wait(most.saturating_sub(start.elapsed()));
        }
        if ended != Drained::Reached {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    ?ended,
                    "frame generation: the card has not run our lists yet; what they use is kept until it has (said once)"
                );
            }
        }
        ended
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    ///
    /// With a queue for the presents they are there twice and taken in turn: the
    /// last frame's own picture is shown while the card is at this one. Those of
    /// the frame before the last have been shown by the time the card comes to this
    /// one's list, though with the card far behind not all may be sent now: the
    /// graphics queue is told to wait for them there ([`HELD_BACK`]). Twice is
    /// enough so, however many frames wait.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(own) = presentqueue::own() {
            self.at ^= 1;
            if let Some(set) = &self.sets[self.at]
                && own.graphics_after_given_back(set.free_at).ok()?
            {
                HELD_BACK.fetch_add(1, Relaxed);
            }
        }
        if let Some(set) = &self.sets[self.at]
            && let p = &set.pictures
            && p.made_for == key
            && p.generated.len() == count
            && p.over_for == over_for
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
        // (Each list and each frame that waits holds the ones before for itself.)
        self.sets[self.at] = Some(Set { pictures: made.clone(), free_at: 0 });
        Some(made)
    }
}

/// Lets go of what lists of ours named once our fence has passed them
/// (`finished`: its completed value).
pub(crate) fn release_finished(retiring: &mut Vec<(u64, Box<dyn std::any::Any + Send>)>, finished: u64) {
    retiring.retain(|(value, _)| !fgdrain::reached(finished, *value));
}

/// Records the car's marks into `list` ([`crate::fgcar`]) and returns the
/// distortion field. A mask of another render size moves to `old`, to be kept
/// until the list has run. Without a mask the frame is generated without the
/// car fix, counted in [`NO_CAR_MASK`].
fn car_field<'a>(
    car: &'a mut Option<crate::fgcar::mask::Mask>,
    old: &mut Option<crate::fgcar::mask::Mask>,
    table: &mut Option<crate::fgcar::mask::Table>,
    list: &ID3D12GraphicsCommandList,
    inputs: &Inputs,
    reset: bool,
) -> Option<&'a ID3D12Resource> {
    static SAID: AtomicBool = AtomicBool::new(false);
    let said = |why: &String| {
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("FSR frame generation car fix: no car mask ({why}); frames go on without it (said once)");
        }
    };
    if car.as_ref().is_some_and(|c| c.size() != inputs.render) {
        *old = car.take();
    }
    if car.is_none() {
        *car = crate::fgcar::mask::Mask::new(inputs.render).inspect_err(said).ok();
    }
    let from = crate::fgcar::mask::Inputs {
        depth: &inputs.copies.depth,
        vectors: &inputs.copies.vectors,
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        vectors_scale: inputs.vectors_scale,
        depth_inverted: inputs.depth_inverted,
        reset,
        fov: inputs.fov,
    };
    // A mask that could not be made was said above.
    let recorded = car.as_mut().map(|mask| mask.record(list, &from).inspect_err(said));
    match recorded {
        Some(Ok((field, held))) => {
            *table = Some(held);
            Some(field)
        }
        Some(Err(_)) | None => {
            NO_CAR_MASK.fetch_add(1, Relaxed);
            None
        }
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
                if crate::ffx::faulted() {
                    give_up(Generator::Fsr, format_args!("AMD's library faulted as it was made"));
                }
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
    let result = unsafe { ngx.create(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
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
    unsafe { ngx.evaluate(list.as_raw(), e.feature.handle as *const c_void, map.params) }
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
        disclose_change("a generator was given up");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    held(&PENDING).clear();
    PENDING_ANY.store(false, Relaxed);
    *held(&SUBMITTED) = None;
    *held(&COPIES) = None;
}

/// How long going off waits for our lists; what they name is kept if they have
/// not run by then.
const OFF_WAIT: Duration = Duration::from_millis(500);

/// Frame generation goes off, and everything it holds with it, or once our lists
/// have run ([`release_parked`]).
fn turn_off(presenting: &mut Option<Presenting>, host: &Host) {
    if let Some(p) = presenting.as_mut() {
        // The last frame's own picture before anything later is presented;
        // then nothing of ours runs when all of it is released.
        p.catch_up(host);
    }
    PARKED.store(!fgdrain::take(presenting, |p| p.wait(OFF_WAIT)), Relaxed);
    forget_inputs();
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    // (After the count: no draw recorded from here on asks for new ones.)
    crate::hudless::forget();
}

/// Frame generation is off, and what it had is let go if our lists have run by now.
fn release_parked() {
    let Ok(mut presenting) = PRESENTING.try_lock() else { return };
    if fgdrain::take(&mut presenting, |p| p.wait(Duration::ZERO)) {
        PARKED.store(false, Relaxed);
        tracing::info!("frame generation: the card has run our last lists; what they used is let go");
    }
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
        turn_off(presenting, host);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            // (Or the one still there from before it went off.)
            if PARKED.swap(false, Relaxed) {
                forget_inputs();
            }
            p.catch_up(host);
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
            *presenting = Some(made);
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
    wanted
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
    if PARKED.load(Relaxed) {
        release_parked();
    }
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let mut target = wanted();
    if target.1 != 0 && crate::fgcommit::short() {
        target.1 = 0;
    }
    if holds(&HOLD) {
        target.1 = 0;
    }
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
    // What still waits is shown in the window as it was when it was made. Paced by
    // the card, it waits on past this present.
    let new = p.swap_chain != *swap_chain;
    if new {
        p.swap_chain = swap_chain.clone();
    }
    if new || p.window != (window, format) || !p.by_card() {
        p.catch_up(host);
    }
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        if !p.by_card() {
            p.line.presented(p.step);
        }
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is. (Behind those that wait.)
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        p.catch_up(host);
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
    if p.feature.as_ref().is_none_or(|f| f.made_for != wanted) {
        // Made below by a vendor's code, which may wait for the graphics queue: that
        // must not wait for a picture only the holder of this lock can show.
        p.catch_up(host);
    }
    if p.line.full() {
        p.show_out(host);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    // (After a pause too: the frame before it is no frame to generate from.)
    let reset = p.anew || inputs.reset || p.earlier.is_none() || p.step > PAUSE;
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
    let mut car = p.car.take();
    let mut car_old = None;
    let mut car_table = None;
    let mut clock = p.clock.take();
    let mut stamp = None;
    let ran = p.makes.run(host, None, |list| {
        stamp = clock.as_mut().and_then(|clock| clock.start(list));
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
                        let distortion = if context.patched.car() {
                            car_field(&mut car, &mut car_old, &mut car_table, list, &inputs, reset)
                        } else {
                            None
                        };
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
                            distortion,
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
        if let Some(clock) = &clock {
            clock.end(list, stamp);
        }
    });
    if let Some(clock) = &mut clock
        && ran
    {
        clock.sent(stamp, What::Made, &p.makes.fence, p.makes.sent);
    }
    p.clock = clock;
    p.car = car;
    // What the list names, until it has run.
    p.makes.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone(), mvfg_retired, car_old, car_table)));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.makes.retire(Box::new(old));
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
            static SAID: [AtomicBool; Generator::ALL.len()] = [const { AtomicBool::new(false) }; Generator::ALL.len()];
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
        // The title's picture is in ours: shown from there, once, in its turn.
        p.anew = true;
        p.earlier = None;
        p.queue_kept(host, now, each);
        drop(presenting);
        WAITING.notify_one();
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    // Under AMD's swap chain (`crate::fsrfg::proxy`) FSR's frame is
    // generated and shown by it, paced by its own thread: the title's own
    // picture is presented now and nothing waits for the pacer.
    if generator == Generator::Fsr && crate::fsrfg::proxy() {
        GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
        p.catch_up(host);
        p.show_kept(host);
        return true;
    }
    // Started anew, the generator had no frame before this one: what it made is at
    // best this picture again, at worst a flash of nothing. (From clancy-larp.)
    if reset {
        p.queue_kept(host, now, each);
        drop(presenting);
        WAITING.notify_one();
        return true;
    }
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // The first generated frame now, if none waits before it; the others and the
    // title's own at even steps from when the card has made it.
    let made_at = p.makes.sent;
    let Some(of) = p.source() else { return aside(p, failed) };
    p.line.push(made_at, now, each, fgpace::from_made(), of);
    p.show_due(host);
    drop(presenting);
    WAITING.notify_one();
    true
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs. False
/// if one may: the caller leaves the buffers and tries again at the next present.
/// (True on a removed device: the resize then fails and says so.)
pub(crate) fn before_resize() -> bool {
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return true };
    // (Let go. The graphics queue may wait for them to be given back.)
    p.tally();
    while let Some(due) = p.line.out(Instant::now()) {
        if let Some(own) = presentqueue::own() {
            own.give_back(due.of.free_at);
        }
    }
    p.line.broken();
    p.line.told.late = 0;
    DROPPED[RESIZED].fetch_add(std::mem::take(&mut p.line.told.overtaken), Relaxed);
    p.tally();
    p.anew = true;
    p.earlier = None;
    let ended = p.wait(Duration::from_secs(2));
    if ended == Drained::Reached {
        // (Another swap chain may take this one's place: `crate::presentqueue::remake`.)
        p.shows = None;
        p.sets = [None, None];
        if generated_each() == 0 && presentqueue::wanted() {
            // Off, and only its lists were waited for: nothing holds the swap chain. (Without that
            // queue the next present lets it go: [`release_parked`].)
            *presenting = None;
            PARKED.store(false, Relaxed);
        }
    }
    ended != Drained::TimedOut
}

/// The times between the pictures of frame generation (generated and the
/// title's own, each when the card had it in its buffer: [`crate::fgclock`]),
/// logged every 5 s while it runs: how evenly they reach the screen, which the
/// title's own present times do not say. With them, of the title's frames
/// its own picture shown late (the next one was there) and the generated
/// pictures let go; and what holds pictures up: the wait of a generated one for
/// its buffer, and our Present calls.
fn shown_pacing(clock: &mut Clock) {
    static LOGGED: Mutex<Option<Instant>> = Mutex::new(None);
    static LATE_LOGGED: AtomicU64 = AtomicU64::new(0);
    static DROPPED_LOGGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let counts = clock.counts();
    let now = Instant::now();
    let mut logged = held(&LOGGED);
    let since = now.duration_since(*logged.get_or_insert(now));
    if since < Duration::from_secs(5) {
        return;
    }
    *logged = Some(now);
    drop(logged);
    let taken = counts.take();
    let mut times = taken.steps;
    // A pause (a menu, a loading screen): not a step between pictures.
    times.retain(|&ms| ms < PAUSE.as_secs_f64() * 1e3);
    if times.len() < 2 {
        return;
    }
    times.sort_by(f64::total_cmp);
    let at = |share: f64| times[((times.len() - 1) as f64 * share).round() as usize];
    let under = |ms: f64| times.iter().filter(|&&t| t < ms).count();
    let over = |ms: f64| times.iter().filter(|&&t| t > ms).count();
    let mean = |(sum, most, n): (f64, f64, u32)| (sum / f64::from(n.max(1)), most);
    let (making, waited, own_waited) = (mean(taken.making), mean(taken.waited), mean(taken.waited_later));
    let late = LATE.load(Relaxed);
    let dropped = [OVERDUE, OVERTAKEN, RESIZED].map(|why| {
        let now = DROPPED[why].load(Relaxed);
        now.wrapping_sub(DROPPED_LOGGED[why].swap(now, Relaxed))
    });
    let made = MADE.swap(0, Relaxed);
    tracing::info!(
        "frame generation: pictures shown {:.1} a second; between them shortest {:.1} ms, median {:.1}, 95th \
         percentile {:.1}, longest {:.1} (by the card's clock); {} of {} under 8 ms, {} over 25 ms; {} of the title's \
         own shown late, {} generated let go ({} overdue, {} for the next frame, {} at a resize); the first made {:.1} ms after the title's present, {} of {} later than \
         waited for; generating {:.1} ms on the card (longest {:.1}), then {:.1} until its list ran (longest \
         {:.1}: the swap chain's buffer free, the card come to it); Present calls {:.2} ms each (longest {:.1}), on {}; the title's queue told to wait for a picture {} times; the \
         title's own sent {:.1} ms after their time (longest {:.1}), then {:.1} until their lists ran (longest {:.1}; above the shortest seen); {} made generated ones held for their distance",
        times.len() as f64 / since.as_secs_f64(),
        at(0.0),
        at(0.5),
        at(0.95),
        at(1.0),
        under(8.0),
        times.len(),
        over(25.0),
        late.wrapping_sub(LATE_LOGGED.swap(late, Relaxed)),
        dropped.iter().sum::<u64>(),
        dropped[OVERDUE],
        dropped[OVERTAKEN],
        dropped[RESIZED],
        MADE_US.swap(0, Relaxed) as f64 / 1e3 / made.max(1) as f64,
        MADE_LATER.swap(0, Relaxed),
        made,
        making.0,
        making.1,
        waited.0,
        waited.1,
        CALLED_US.swap(0, Relaxed) as f64 / 1e3 / times.len() as f64,
        CALLED_MOST_US.swap(0, Relaxed) as f64 / 1e3,
        if presentqueue::own().is_some() { "a queue of their own" } else { "the graphics queue" },
        HELD_BACK.swap(0, Relaxed),
        OWN_AFTER_US.swap(0, Relaxed) as f64 / 1e3 / OWN.swap(0, Relaxed).max(1) as f64,
        OWN_AFTER_MOST_US.swap(0, Relaxed) as f64 / 1e3,
        own_waited.0,
        own_waited.1,
        SPACED.swap(0, Relaxed),
    );
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    // At normal it waits for a processor behind the title's job threads, which spin
    // there, for longer than a step. It sleeps but for a list a picture. (As
    // larp-more-better has it.)
    crate::threadpol::highest();
    let Some(host) = crate::host::host() else { return };
    let mut presenting = held(&PRESENTING);
    loop {
        presenting = match presenting.as_mut().and_then(|p| p.show_due(host)) {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(time) => WAITING.wait_timeout(presenting, time).unwrap_or_else(|e| e.into_inner()).0,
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
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} generated by FSR without the car fix's mask, {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&NO_CAR_MASK) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        DROPPED.iter().map(take).sum::<f64>() / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::*;

    const SIZE: [u32; 2] = [1920, 1080];
    const WINDOW: [u32; 2] = [3840, 2160];

    /// Pictures shown from both queues while the graphics queue has long lists of a
    /// title's: from their own, one is in its buffer while such a list still runs;
    /// from the graphics queue it is not. Then the title's own present between the
    /// queues, and the buffers given back.
    #[test]
    #[ignore = "needs a card and a desktop (a small window for some seconds)"]
    fn a_picture_does_not_stand_in_line_with_the_titles_work() {
        let host = crate::host::host().expect("a host");
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let hwnd = crate::host::test_window();
        // SAFETY: plain creations.
        let mut swap_chain: IDXGISwapChain3 = unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a factory");
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: WINDOW[0],
                Height: WINDOW[1],
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            factory.CreateSwapChainForHwnd(host.graphics_queue(), hwnd, &desc, None, None).expect("a swap chain").cast().unwrap()
        };
        let mut p = Presenting::new(host, &swap_chain, (WINDOW, format)).expect("a presenting side");
        let mut behind = Vec::new();
        for own in [false, true] {
            // SAFETY: nothing of ours runs or holds a buffer.
            unsafe { swap_chain.ResizeBuffers(3, WINDOW[0], WINDOW[1], format, DXGI_SWAP_CHAIN_FLAG(0)) }.expect("resized");
            if own {
                // Turned on: another swap chain, once nothing holds this one.
                drop(p);
                swap_chain = presentqueue::remake(swap_chain, host.graphics_queue(), &host.device).expect("made again");
                p = Presenting::new(host, &swap_chain, (WINDOW, format)).expect("a presenting side");
            }
            assert_eq!(presentqueue::own().is_some(), own);
            let mut late = 0;
            for _ in 0..40 {
                let pictures = p.pictures_for(SIZE, format, 1, &[]).expect("pictures");
                let mut clock = p.clock.take();
                let mut stamp = None;
                assert!(p.makes.run(host, None, |list| {
                    stamp = clock.as_mut().and_then(|c| c.start(list));
                    crate::host::test_work(host, list, 2);
                    if let Some(c) = &clock {
                        c.end(list, stamp);
                    }
                }));
                if let Some(c) = &mut clock {
                    c.sent(stamp, What::Made, &p.makes.fence, p.makes.sent);
                }
                p.clock = clock;
                p.makes.retire(Box::new(pictures));
                let source = p.source().expect("pictures");
                let made_at = p.makes.sent;
                p.show(host, &Due { shown: Shown::Generated(0), made_at, of: source.clone() });
                // The title's next frame, sent whole, and the picture due in the middle of it.
                for _ in 0..6 {
                    assert!(p.makes.run(host, None, |list| crate::host::test_work(host, list, 5)));
                }
                // (The kept picture waits for the list that made it, not for these.)
                let last = p.makes.sent;
                p.show(host, &Due { shown: Shown::Kept, made_at, of: source });
                let (fence, value) = match (&p.shows, own) {
                    (Some(shows), true) => (shows.fence.clone(), shows.sent),
                    _ => (p.makes.fence.clone(), p.makes.sent),
                };
                // SAFETY: our fences.
                unsafe {
                    while fence.GetCompletedValue() < value {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    late += u32::from(p.makes.fence.GetCompletedValue() >= last);
                }
            }
            assert_eq!(p.wait(Duration::from_secs(5)), Drained::Reached);
            let counts = p.clock.as_mut().unwrap().counts().take();
            println!(
                "own queue {own}: shown behind all of the title's work in {late} of 40; waits for a buffer {:.2?}; held back {}",
                counts.waited,
                HELD_BACK.swap(0, Relaxed)
            );
            behind.push(late);
            p.shows = None;
            p.sets = [None, None];
        }
        assert_eq!(behind[0], 40);
        assert!(behind[1] < 4, "{behind:?}");
        // The card a frame and more behind: as the title's thread and the pacer do it.
        // (Fewer pictures than a screen of 60 Hz takes: else they wait for that.)
        const TITLE: Duration = Duration::from_millis(45);
        let mut steps = Vec::new();
        let mut work = 5;
        let start = Instant::now();
        for n in 0..100u32 {
            let present = start + TITLE * n;
            while Instant::now() < present {
                let time = p.show_due(host).unwrap_or(TITLE).min(present.saturating_duration_since(Instant::now()));
                std::thread::sleep(time.min(Duration::from_millis(1)));
            }
            // As much work as keeps the card about a frame and a half behind.
            for _ in 0..4 {
                assert!(p.makes.run(host, None, |list| crate::host::test_work(host, list, work)));
            }
            if p.line.full() {
                p.show_out(host);
            }
            let pictures = p.pictures_for(SIZE, format, 1, &[]).expect("pictures");
            p.makes.retire(Box::new(pictures));
            let mut clock = p.clock.take();
            let mut stamp = None;
            assert!(p.makes.run(host, None, |list| {
                stamp = clock.as_mut().and_then(|c| c.start(list));
                crate::host::test_work(host, list, 1);
                if let Some(c) = &clock {
                    c.end(list, stamp);
                }
            }));
            if let Some(c) = &mut clock {
                c.sent(stamp, What::Made, &p.makes.fence, p.makes.sent);
            }
            p.clock = clock;
            let (made_at, of) = (p.makes.sent, p.source().expect("pictures"));
            // SAFETY: our fence.
            let behind = p.makes.lists.iter().filter(|l| l.sent > unsafe { p.makes.fence.GetCompletedValue() }).count();
            match behind {
                0..=5 => work += 1,
                9.. if work > 1 => work -= 1,
                _ => {}
            }
            p.line.push(made_at, Instant::now(), 1, true, of);
            p.show_due(host);
            if n == 40 {
                p.clock.as_mut().unwrap().counts().take();
            }
        }
        while let Some(time) = p.show_due(host) {
            std::thread::sleep(time.min(Duration::from_millis(1)));
        }
        assert_eq!(p.wait(Duration::from_secs(5)), Drained::Reached);
        let counts = p.clock.as_mut().unwrap().counts().take();
        steps.extend(counts.steps);
        steps.sort_by(f64::total_cmp);
        let near = steps.iter().filter(|&&ms| ms < 5.0).count();
        println!(
            "card behind: steps {:.1} / {:.1} / {:.1} ms (5th, 50th, 95th of 100), {near} of {} under 5 ms; made {:.1} ms after \
             the present; told to wait {} times; own pictures sent {:.1} ms after their time (longest {:.1}, {} late), then \
             {:.1} ms to their lists (longest {:.1}), the first ones {:.1} (longest {:.1}); {} held",
            steps[steps.len() / 20],
            steps[steps.len() / 2],
            steps[steps.len() * 19 / 20],
            steps.len(),
            MADE_US.swap(0, Relaxed) as f64 / 1e3 / MADE.swap(0, Relaxed).max(1) as f64,
            HELD_BACK.swap(0, Relaxed),
            OWN_AFTER_US.swap(0, Relaxed) as f64 / 1e3 / OWN.swap(0, Relaxed).max(1) as f64,
            OWN_AFTER_MOST_US.swap(0, Relaxed) as f64 / 1e3,
            LATE.swap(0, Relaxed),
            counts.waited_later.0 / f64::from(counts.waited_later.2.max(1)),
            counts.waited_later.1,
            counts.waited.0 / f64::from(counts.waited.2.max(1)),
            counts.waited.1,
            SPACED.swap(0, Relaxed)
        );
        assert!(near * 5 < steps.len(), "{steps:?}");
        // The title's own present between the queues.
        let queue = presentqueue::own().expect("its own queue");
        for shade in 0..8u8 {
            // SAFETY: our swap chain.
            let buffer: ID3D12Resource =
                unsafe { swap_chain.GetBuffer(swap_chain.GetCurrentBackBufferIndex()) }.expect("a buffer");
            let staging = queue.staging(&buffer).expect("a picture between the queues");
            assert!(p.makes.run(host, None, |list| {
                let target = host.rtv(0, Some(&staging), None);
                // SAFETY: an open list; the picture is in a buffer's state of rest.
                unsafe {
                    list.ResourceBarrier(&[transition(&staging, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    list.ClearRenderTargetView(target, &[f32::from(shade) / 8.0, 0.5, 0.5, 1.0], None);
                    list.ResourceBarrier(&[transition(&staging, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
                }
            }));
            queue.copy_to(&buffer).expect("copied");
            // SAFETY: the buffer's list is on its queue.
            unsafe { swap_chain.Present(0, DXGI_PRESENT(0)) }.ok().expect("presented");
        }
        assert_eq!(p.wait(Duration::from_secs(5)), Drained::Reached);
        assert!(queue.drained(Duration::from_secs(5)));
        // Another count: the queue stays the one it was made on.
        p.shows = None;
        p.sets = [None, None];
        // SAFETY: as above.
        unsafe { swap_chain.ResizeBuffers(2, WINDOW[0], WINDOW[1], format, DXGI_SWAP_CHAIN_FLAG(0)) }.expect("resized");
        p.pictures_for(SIZE, format, 1, &[]).expect("pictures");
        p.show_kept(host);
        assert_eq!(p.wait(Duration::from_secs(5)), Drained::Reached);
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("the device is there");
        crate::host::close_test_window(hwnd);
    }
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    /// The title's reset goes on where the thread that shows pictures stands still.
    #[test]
    fn a_reset_does_not_wait_for_ever_for_a_picture() {
        let shows = Mutex::new(());
        let showing = held(&shows);
        assert!(held_within(&shows, Duration::from_millis(5)).is_none());
        drop(showing);
        assert!(held_within(&shows, Duration::from_millis(5)).is_some());
    }

    #[test]
    fn a_reset_holds_generation_for_its_presents_and_no_longer() {
        let hold = AtomicU32::new(0);
        assert!(!holds(&hold));
        hold.store(HOLD_PRESENTS, Relaxed);
        assert_eq!((0..HOLD_PRESENTS + 5).filter(|_| holds(&hold)).count() as u32, HOLD_PRESENTS);
        assert!(!holds(&hold));
    }
}

#[cfg(test)]
mod disclosure_tests {
    use super::*;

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
