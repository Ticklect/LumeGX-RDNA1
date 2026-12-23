//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/larp`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`larp_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). It reads a
//! piece's system copy with a copy that fails instead of faulting
//! (`crate::safecopy` `copy_known`): a page decommitted by then leaves the
//! rectangles zeroed and not drawn (counted in the pieces' line), and one
//! handed out again holds the next owner's bytes, as on the console. A
//! read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB at the map's success, a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`; a new small page is refused when the
//! counter stands at the budget. The title tries a refused map again at once,
//! over and over: a thread's retries that would be refused again are, without
//! the lock ([`stays_refused`]). The peak is kept. This module keeps its
//! own count from what it holds, for the frame line beside the title's.
//!
//! **The loan.** A budget [`lower_budget`] lowered holds the title to less
//! than its console gives it, and while the game runs the title copes by
//! its own means (its fit, its pressure levels). It cannot while it holds
//! the game until the streaming around a point is in (its streaming pause,
//! [`STREAMING_PAUSE`] of `g_sys_pause_q`): with the pool full of what it
//! may not give back, nothing it waits for can come in, and
//! `xmem_stream_pressure_frame_update_q` takes that for a deadlock. Once
//! the pool was refused at its highest pressure level with nothing to give
//! back three times, and the requests it watches neither fell in number
//! nor moved since its last look, it breaks into the debugger while the
//! pause is held: `int3`, exception 0x80000003 at title+0x2279daa in build
//! 1.0.2.1, with `al` = 2 (the pause byte) at the break (#1523). So in that
//! pause a hand-out the lowered budget refuses raises the budget instead
//! (a loan, [`Locked::lend`]): by what the hand-out needs and [`LOAN_STEP`]
//! more, up to a ceiling of the pool's use and the card's room under its
//! target, at most the title's own budget ([`loan_ceiling`]), which every
//! new look at the card in the pause may lower ([`Locked::pause_ceiling`]).
//! The ceiling bounds all the pool's growth in the pause: the budget the
//! title sees stands at most at it, never under the use ([`Locked::settle`]),
//! so a hand-out under the lowered budget and the title's own reservations
//! from the pool are held to the card's room too. The budget is settled so as
//! a hand-out starts, again before each of its loans, and as a hand-out or a
//! release ends: a loan is decided against the very ceiling the budget was
//! just held to, and the title gets its lock back with the budget held to the
//! last look read. A look that comes between two hand-outs or releases is
//! taken at the next. With no figures of the card nothing is lent and
//! nothing held. A map refused after its loans (a
//! later chunk that finds no room, the arena not open) takes them back
//! ([`Locked::unlend`]): only what is handed out stays lent. Once the pause
//! is over the budget goes back to the lowered one at every hand-out and
//! release: at once where the pause held it under, with the use where it
//! lent past ([`repaid`]), never under the use.
//!
//! A loan at a refused hand-out alone comes too late for a pause that begins
//! with the pool full already. The title runs its check once a frame, in the
//! pause or not, and counts its refusals in both: a pool that was full before
//! the pause has the count over three, and the flag a refusal set before the
//! pause is still up at the first check in it, which then breaks, whatever was
//! lent in between. So the layer comes before that check
//! ([`before_pressure_check`]): in the pause it keeps [`LOAN_STEP`] of the
//! budget free, up to the same ceiling, and where that made room it takes the
//! flag down, which starts the title's count again. At the ceiling the flag
//! stays and the title's check decides, as with its own budget.
//!
//! The same is lent in the title's menus and on its map (the front end's
//! answer, [`set_menu_probe`]): the title does not thin the world there, so a
//! pool full under a lowered budget refuses what the screen waits for, for as
//! long as it is open. At most [`MENU_LOAN`] past the lowered budget and never
//! past the title's own; nothing is held under the lowered budget there.
//!
//! And at any other time to the loads of the title's loader, which are all but
//! texture detail, by the card's room and what the textures can give ([`needed`]).
//!
//! Texture detail can have a limit of its own ([`limit`]).
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! On a small page that others still use, only the slots a read still writes
//! rest; they are looked at again before a new small page is taken.
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub mod limit;
pub mod needed;

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
    /// `g_sys_pause_q`, the title's pause reasons (a byte), of which
    /// [`STREAMING_PAUSE`] is the one the loan goes by; 0: none known (no
    /// loan).
    pub pause: usize,
}

/// The bit of `g_sys_pause_q` held while the title holds the game until
/// the streaming around a point is in (module comment, **The loan**).
/// `sys_pause_update_q` holds a bit for each kind of pause request held,
/// bit 1 for kind 2, and the title makes a request of kind 2 at one site
/// only: the wait for the streaming around a point, while some of what it
/// counts there is not in.
pub const STREAMING_PAUSE: u8 = 1 << 1;

/// The least a loan raises the budget by past what its hand-out needs: room
/// for the next hand-outs of the same wait, and for the title's own
/// reservations from the pool (its jobs' pages, which it refuses itself at
/// the budget) without a loan each.
const LOAN_STEP: u64 = 64 << 20;

/// The most the pool may pass a lowered budget by in the title's menus and on
/// its map (the bound larp-amd 730235c found enough on 8 GB cards).
const MENU_LOAN: u64 = 384 << 20;

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// A category of at most this keeps the title's budget where the pool's is
/// lowered ([`category_budgets`]).
const SMALL_CATEGORY: u64 = 64 << 20;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// The title's own pool budget and the one [`lower_budget`] lowered it to,
/// in bytes; both 0 while the title's stands (nothing is lent).
static OWN: AtomicU64 = AtomicU64::new(0);
static LOWERED: AtomicU64 = AtomicU64::new(0);
/// The most the pool may hold in the title's streaming pause held now
/// ([`Locked::pause_ceiling`]), set at the pause's first hand-out or
/// release with figures of the card; 0 while none is set in one.
static CEILING: AtomicU64 = AtomicU64::new(0);
/// The count of looks at the card ([`crate::cardmem::room`]) that
/// [`CEILING`] was last set at.
static CEILING_LOOK: AtomicU64 = AtomicU64::new(0);
/// Loans made since the start ([`Locked::lend`]).
static LOANS: AtomicU64 = AtomicU64::new(0);
/// What was said in the streaming pause held now ([`SAID_LENT`],
/// [`SAID_HELD`], [`SAID_BLIND`], [`SAID_PAUSE`]), each once a pause; cleared as it ends.
static PAUSE_SAID: AtomicU8 = AtomicU8::new(0);
const SAID_LENT: u8 = 1;
const SAID_HELD: u8 = 2;
const SAID_BLIND: u8 = 4;
/// The pause's start, with its ceiling.
const SAID_PAUSE: u8 = 8;
/// Lent in a menu or on the map.
const SAID_MENU: u8 = 16;
/// The title's check ran in the pause held now ([`before_pressure_check`]).
const PAUSE_CHECKED: u8 = 32;
/// Whether the title is in a menu or on its map ([`set_menu_probe`]).
static MENU: OnceLock<fn() -> bool> = OnceLock::new();
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`larp_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The length of the reservation [`open`] was given, which the title is told as its windows'
/// size (the arena is its whole 64 KiB pages).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed) as u64, RESERVED.load(Relaxed) as u64);
    size != 0 && at < base + size && base < at.saturating_add(len.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    size != 0 && at >= base && at.checked_add(len).is_some_and(|end| end <= base + size)
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
}

/// The front end's answer to whether the title is in a menu or on its map,
/// with the world loaded ([`in_menu`]).
pub fn set_menu_probe(probe: fn() -> bool) {
    let _ = MENU.set(probe);
}

/// Whether the title is in a menu or on its map: asked at most every 200 ms
/// (the answer walks the title's interface tables), and only once a hand-out
/// was refused or something is lent (and by the pipelines' progress, four times a second while
/// any are left to make, `crate::pipeline::make`).
pub(crate) fn in_menu() -> bool {
    #[cfg(test)]
    {
        tests::T_MENU.load(Relaxed)
    }
    #[cfg(not(test))]
    {
        if let Some(answer) = in_menu_known() {
            return answer;
        }
        let answer = MENU.get().is_some_and(|probe| probe());
        MENU_LAST.store(tick() << 1 | u64::from(answer), Relaxed);
        answer
    }
}

/// The time of [`in_menu`]'s last ask in ms, times two, and its answer.
#[cfg(not(test))]
static MENU_LAST: AtomicU64 = AtomicU64::new(0);

/// The system's tick count, in ms: a full pool is asked for hundreds of
/// thousands of times a second.
#[cfg(not(test))]
fn tick() -> u64 {
    // SAFETY: no arguments, no preconditions.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

/// [`in_menu`]'s answer where it needs no new ask; none once the last is 200 ms old.
fn in_menu_known() -> Option<bool> {
    #[cfg(test)]
    {
        Some(tests::T_MENU.load(Relaxed))
    }
    #[cfg(not(test))]
    {
        if MENU.get().is_none() {
            return Some(false);
        }
        let last = MENU_LAST.load(Relaxed);
        (last != 0 && tick() < (last >> 1) + 200).then_some(last & 1 != 0)
    }
}

/// The budget [`install`] takes for `--stream-budget auto`: resolved when the
/// pager opens ([`lower_budget`]) by the dedicated memory of the host's adapter
/// ([`auto_budget_mb`]).
pub const AUTO_BUDGET: u64 = u64::MAX;

/// The streamed-memory budget in MB for `--stream-budget auto` on a card of
/// `dedicated_mb` MB of its own memory (`DXGI_ADAPTER_DESC1::DedicatedVideoMemory`,
/// as the log's `host device: selected high-performance adapter ... vram_mb`
/// says it), with what the tier stands on. Cards are classed by the size they
/// are sold as: an 8 GB card reports a little under 8192 (8150 on an RX 5700
/// XT), a 6 GB one a little under 6144.
/// - 7 GiB and up: 3000, the launch script's budget for its 8 GB card since
///   1.0.9 (at 2500 the title's pool stayed full outdoors and its texture loads
///   waited for seconds), and on a larger card what it has past what a run
///   with that budget comes to: 11 GiB as a Series S, 14.5 as a Series X or
///   PS5 Pro. The title's own budget, 3977 MB as a Series S and 6236 as a
///   Series X, is never passed ([`lower_budget`]), so a Series S has it from
///   12 GB on and a Series X from 18.
/// - 5 to 7 GiB (6 GB cards): 2500. At 2000, as until 1.0.12, loads waited for
///   seconds on most of the PCs whose logs we have, and the title's stop at a
///   starved pool was met; clancy-larp names 2200 to 2500 as what worked for
///   its players. Up to 500 MB more of the card are taken for it, which only
///   texture detail gives back ([`limit`]).
/// - under 5 GiB (4 GB cards): 1500, the budget the docs give a 4 GB card.
/// - not known (0): 3000, as before.
pub fn auto_budget_mb(dedicated_mb: u64, console: crate::console::Console) -> (u64, &'static str) {
    let run = match console {
        crate::console::Console::SeriesS => 11 * 1024,
        crate::console::Console::SeriesX => 14 * 1024 + 512,
    };
    match dedicated_mb {
        0 => (3000, "the card's memory is not known: the budget of an 8 GB card"),
        mb if mb > run => (3000 + (mb - run), "a card with room past what a run takes"),
        mb if mb >= 7 * 1024 => (3000, "a card of 8 GB or more"),
        mb if mb >= 5 * 1024 => (2500, "a card of 6 GB"),
        _ => (1500, "a card of 4 GB or less"),
    }
}

/// The pool budget in bytes [`ASKED`] stands for: [`AUTO_BUDGET`] resolved by
/// the host's adapter ([`auto_budget_mb`]; said once), anything else as asked.
fn asked_budget() -> u64 {
    let asked = ASKED.load(Relaxed);
    if asked != AUTO_BUDGET {
        return asked;
    }
    // The host device is normally made before the title's graphics init opens
    // the pager; this makes it here otherwise, as its first use would.
    let dedicated_mb = crate::host::host().map_or(0, |h| h.caps.dedicated_memory >> 20);
    let (mb, why) = auto_budget_mb(dedicated_mb, crate::console::current());
    tracing::info!(
        dedicated_mb,
        budget_mb = mb,
        "streamed memory: budget auto (--stream-budget auto): {why}"
    );
    mb << 20
}

/// The title's category budgets once the pool's goes from `own` to `asked`:
/// the large ones in the pool's ratio, in 64 KiB; one of at most
/// [`SMALL_CATEGORY`] as the title set it.
///
/// The title keeps the use of each category against its budget and thins the
/// textures of one that is over. Its small ones (16, 8, 16 and 1 MB as a
/// Series S, 64, 8, 64 and 1 as a Series X) are the map's and the interface's:
/// lowered with the pool, menus and the map loaded slowly or never finished
/// (larp 8c7ab4e2d, larp-amd 730235c, clancy-larp a5c6a46), for some tens of
/// MB. A pool of less than twice what the small ones hold lowers them too.
fn category_budgets(title: [u64; CATEGORIES], asked: u64, own: u64) -> [u64; CATEGORIES] {
    let small: u64 = title.iter().filter(|&&c| c <= SMALL_CATEGORY).sum();
    let keep = small <= asked / 2;
    title.map(|c| {
        if keep && c <= SMALL_CATEGORY {
            c
        } else {
            (u128::from(c) * u128::from(asked) / u128::from(own)) as u64 & !0xFFFF
        }
    })
}

/// The budget the launch asked for (`larp run --stream-budget`) takes
/// the place of the title's, with the large category budgets lowered in its
/// ratio ([`category_budgets`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
fn lower_budget() {
    let asked = asked_budget() & !0xFFFF;
    if asked == 0 {
        return;
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own != 0 && asked >= own && ASKED.load(Relaxed) == AUTO_BUDGET {
        tracing::info!(title_mb = own >> 20, "streamed memory: the card has room for the title's own budget, which stays");
        return;
    }
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for (--stream-budget) is not below the title's, which stays"
        );
        return;
    }
    let at = |i: usize| (t.categories + i * 8) as *mut u64;
    // SAFETY: the title's ten budgets, eight bytes each, in its mapped
    // image; its init thread is in the pager's init and nothing reads
    // them before a hand-out.
    let titles: [u64; CATEGORIES] = std::array::from_fn(|i| unsafe { at(i).read_volatile() });
    let lowered = category_budgets(titles, asked, own);
    for (i, &c) in lowered.iter().enumerate() {
        // SAFETY: as above.
        unsafe { at(i).write_volatile(c) };
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    OWN.store(own, Relaxed);
    LOWERED.store(asked, Relaxed);
    needed::SHARE.store(lowered.iter().sum(), Relaxed);
    let mb = |c: [u64; CATEGORIES]| c.map(|c| format!("{:.1}", c as f64 / 1048576.0)).join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB (--stream-budget), its category budgets from {} MB to {} MB",
        own >> 20,
        asked >> 20,
        mb(titles),
        mb(lowered)
    );
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    RESERVED.store(len, Relaxed);
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    *state() = Some(State::new(base, pages));
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let native = unsafe { (t.budget as *const u64).read_volatile() };
    lower_budget();
    // SAFETY: the title's ten budgets, as in [`lower_budget`].
    let share = (0..CATEGORIES).map(|i| unsafe { ((t.categories + i * 8) as *const u64).read_volatile() }).sum();
    limit::start(native, share);
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", pages as usize * PAGE),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    crate::rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl std::ops::Deref for Locked {
    type Target = Title;
    fn deref(&self) -> &Title {
        self.0
    }
}

/// What is read of the title's figures: under its lock ([`Locked`]) they hold still; without it
/// each is as it is at that moment ([`stays_refused`]).
impl Title {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes on eight in its image; written
        // under its lock.
        unsafe { (self.used as *const u64).read_volatile() }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        limit::loads_refused();
        // SAFETY: the title's flag, a byte in its image. (Written only where it is not set: a
        // thread that is refused over and over leaves the counters' line to the others.)
        unsafe {
            let starved = self.starved as *mut u8;
            if starved.read_volatile() != 1 {
                starved.write_volatile(1);
            }
        }
    }
    /// Whether the title holds its streaming pause ([`STREAMING_PAUSE`]);
    /// never with `LARP_STREAM_LOAN=0` ([`stream_loan_on`]), which leaves
    /// the lowered budget as before the loan.
    fn streaming_pause(&self) -> bool {
        if !stream_loan_on() {
            return false;
        }
        // SAFETY: the title's pause reasons, a byte in its image, written
        // under the title's own lock of its pause requests: a read without
        // it sees the byte before or after a change, either of which is a
        // state the title was in.
        self.pause != 0 && unsafe { (self.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0
    }
}

impl Locked {
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn starved(&self) -> bool {
        // SAFETY: as above.
        unsafe { (self.0.starved as *const u8).read_volatile() != 0 }
    }
    fn unstarve(&self) {
        // SAFETY: as above.
        unsafe { (self.0.starved as *mut u8).write_volatile(0) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
    fn set_budget(&self, v: u64) {
        // SAFETY: the title's pool budget, eight bytes in its image; the
        // title reads it under the lock this holds (its own reservations
        // from the pool, `xmem_pool_reserve_q`, take the same lock).
        unsafe { (self.0.budget as *mut u64).write_volatile(v) }
    }

    /// A hand-out of `asked` bytes does not fit under the budget as the
    /// hand-out's settle left it. The budget is settled again first
    /// ([`Locked::settle`]): a look at the card or a change of the pause
    /// since then is taken before anything is decided, and a loan is decided
    /// against the very ceiling that settle held the budget to, never with
    /// the budget over it (review on #2203). Then true where the hand-out fits
    /// under the budget so settled; in the title's streaming pause, true
    /// where the budget is raised to fit it ([`loan`]); false (the hand-out
    /// is refused) outside the pause (but for a menu's loan and a needed
    /// load's, [`needed`]), where no budget was lowered, with no
    /// figures of the card, or where it would not fit under the pause's
    /// ceiling ([`Locked::pause_ceiling`]). The first loan of a pause is
    /// said, and a pause with no figures to lend by.
    fn lend(&self, asked: u64) -> bool {
        #[cfg(test)]
        tests::at_lend();
        let pause = self.settle();
        if limit::active(self).is_some() {
            return self.admit(asked);
        }
        let Some(need) = self.used().checked_add(asked) else {
            return false;
        };
        if need <= self.budget() {
            return true;
        }
        let mb = |b: u64| b >> 20;
        let (ceiling, room) = match pause {
            Pause::Off => return self.lend_in_menu(asked) || self.lend_needed(asked),
            Pause::Blind => {
                if PAUSE_SAID.fetch_or(SAID_BLIND, Relaxed) & SAID_BLIND == 0 {
                    tracing::info!(
                        "streamed memory: the title holds the game for the streaming around a point and its pool is \
                         full at {} MB, with no figures of the card's memory: nothing is lent in this pause",
                        mb(self.used())
                    );
                }
                return false;
            }
            Pause::Held { ceiling, room } => (ceiling, room),
        };
        let Some(to) = loan(self.used(), asked, self.budget(), ceiling) else {
            return false;
        };
        if PAUSE_SAID.fetch_or(SAID_LENT, Relaxed) & SAID_LENT == 0 {
            tracing::info!(
                budget_mb = mb(self.budget()),
                own_mb = mb(OWN.load(Relaxed)),
                card_room_mb = mb(room),
                past_room = loan_past_room(),
                "streamed memory: the title holds the game for the streaming around a point and its pool is full at \
                 {} MB: hand-outs past the budget are lent in this pause up to {} MB, its use and the card's room \
                 (so that it does not take the pool for deadlocked)",
                mb(self.used()),
                mb(ceiling)
            );
        }
        self.set_budget(to);
        LOANS.fetch_add(1, Relaxed);
        true
    }

    /// [`Locked::lend`] outside the streaming pause: true where the title is
    /// in a menu or on its map and the budget is raised to fit the hand-out,
    /// at most [`MENU_LOAN`] past the lowered one and never past the title's.
    /// The first loan of a menu is said.
    fn lend_in_menu(&self, asked: u64) -> bool {
        let lowered = LOWERED.load(Relaxed);
        if lowered == 0 || !stream_loan_on() || !in_menu() {
            return false;
        }
        let ceiling = menu_ceiling(lowered);
        let Some(to) = loan(self.used(), asked, self.budget(), ceiling) else {
            return false;
        };
        if PAUSE_SAID.fetch_or(SAID_MENU, Relaxed) & SAID_MENU == 0 {
            tracing::info!(
                "streamed memory: a menu or the map is open and the pool is full at {} MB of its {} MB: hand-outs past \
                 the budget are lent up to {} MB while it is",
                self.used() >> 20,
                lowered >> 20,
                ceiling >> 20
            );
        }
        self.set_budget(to);
        LOANS.fetch_add(1, Relaxed);
        true
    }

    /// The most the pool may hold in the title's streaming pause
    /// ([`loan_ceiling`]), by the card's `room` at the `look` a settle took
    /// ([`crate::cardmem::room`]): set at the pause's first hand-out or
    /// release with figures of the card, then at every new look lowered to
    /// what that look gives with the use then, never raised and never under
    /// the use. A ceiling of one look would not see the room fall as the
    /// card's other memory grows over a long pause. Taking a look's room
    /// again with the use grown since would count that growth twice before
    /// the card shows it, so only a new look moves the ceiling, and only
    /// down: the pool's own loads, once on the card, take from the room what
    /// they add to the use, and leave the sum where it was.
    fn pause_ceiling(&self, look: u64, room: u64) -> u64 {
        let ceiling = CEILING.load(Relaxed);
        if ceiling != 0 && CEILING_LOOK.load(Relaxed) == look {
            return ceiling;
        }
        let used = self.used();
        let fresh = pause_ceiling_for(used, OWN.load(Relaxed), Some(room), loan_past_room());
        let ceiling = if ceiling == 0 { fresh } else { ceiling.min(fresh).max(used) };
        CEILING.store(ceiling, Relaxed);
        CEILING_LOOK.store(look, Relaxed);
        ceiling
    }

    /// The title's check of a starved pool is next, in the streaming pause
    /// `pause` with this `ceiling` and card's `room`: at least [`LOAN_STEP`]
    /// of the budget is made free, and as much more where the pool was refused
    /// since the last check, up to the ceiling. The refusal is taken back
    /// ([`Title::starved`]) where the budget was raised for it, and at the
    /// pause's first check where there is room at all: that one may be from
    /// before the pause, with the loan for it made since.
    fn lend_before_check(&self, ceiling: u64, room: u64) {
        let (used, budget, starved) = (self.used(), self.budget(), self.starved());
        let first = PAUSE_SAID.fetch_or(PAUSE_CHECKED, Relaxed) & PAUSE_CHECKED == 0;
        let free = used.saturating_add(LOAN_STEP);
        let wanted = if starved { free.max(budget.saturating_add(LOAN_STEP)) } else { free };
        let to = (wanted.min(ceiling) & !0xFFFF).max(budget);
        if to > budget {
            self.set_budget(to);
            LOANS.fetch_add(1, Relaxed);
            if PAUSE_SAID.fetch_or(SAID_LENT, Relaxed) & SAID_LENT == 0 {
                tracing::info!(
                    used_mb = used >> 20,
                    budget_mb = budget >> 20,
                    ceiling_mb = ceiling >> 20,
                    card_room_mb = room >> 20,
                    starved,
                    "streamed memory: the title holds the game for the streaming around a point and its pool is nearly \
                     full: the budget is lent up to {} MB before the title checks the pool, and further as it fills",
                    to >> 20
                );
            }
        }
        if starved && (to > budget || first && to > used) {
            self.unstarve();
        }
    }

    /// The budget and the count of loans now, for [`Locked::unlend`].
    fn loans(&self) -> (u64, u64) {
        (self.budget(), LOANS.load(Relaxed))
    }

    /// A hand-out refused after loans made for it ([`Locked::lend`]) leaves
    /// nothing handed out: the budget goes back to what it was `before`
    /// them ([`Locked::loans`], taken under the same hold of the lock), and
    /// so does the count of loans. Never under the use: the title's count is
    /// back where it was then, and at most the budget then. The hand-out's
    /// last settle ([`alloc_map`]) then keeps it to the pause as it is by
    /// then.
    fn unlend(&self, before: (u64, u64)) {
        LOANS.store(before.1, Relaxed);
        if self.budget() != before.0 {
            self.set_budget(before.0.max(self.used().saturating_add(0xFFFF) & !0xFFFF));
        }
    }

    /// The budget the title sees, kept to its streaming pause; at every
    /// hand-out and release. In the pause, with a lowered budget and figures
    /// of the card, the budget stands at most at the pause's ceiling, never
    /// under the use ([`Locked::pause_ceiling`]): the card's room bounds all
    /// the pool's growth in the pause, not only what a loan lets past the
    /// lowered budget ([`Locked::lend`]), but also the hand-outs that fit
    /// under it and the title's own reservations from the pool, which it
    /// checks against the budget itself. With no figures the budget is left
    /// as it stands, as without the pause. Once the pause is over the budget
    /// goes back to the lowered one: at once where the pause held it under,
    /// with the use where it lent past ([`repaid`]). Said once a pause where
    /// the pause held the budget under the lowered one, and at the end of a
    /// pause where anything was said in it. The pause byte and the card's
    /// room are read once each, and what was found is given back ([`Pause`]):
    /// a loan is decided by it ([`Locked::lend`]), so by the ceiling the
    /// budget was held to.
    fn settle(&self) -> Pause {
        if let Some(limit) = limit::active(self) {
            self.settle_limited(limit);
            return Pause::Off;
        }
        self.settle_without();
        let lowered = LOWERED.load(Relaxed);
        if lowered == 0 {
            return Pause::Off;
        }
        let budget = self.budget();
        let mb = |b: u64| b >> 20;
        if !self.streaming_pause() {
            if CEILING.load(Relaxed) == 0 && budget == lowered && PAUSE_SAID.load(Relaxed) == 0 {
                return Pause::Off;
            }
            CEILING.store(0, Relaxed);
            // What a menu was lent stays lent while it is open.
            if budget >= lowered && PAUSE_SAID.load(Relaxed) & SAID_MENU != 0 && in_menu() {
                return Pause::Off;
            }
            let said = PAUSE_SAID.swap(0, Relaxed);
            if said != 0 {
                tracing::info!(
                    loans = LOANS.load(Relaxed),
                    "streamed memory: {} is over with the budget at {} MB (in use {} MB); it goes back to {} MB{}",
                    if said == SAID_MENU { "the menu or map" } else { "the title's streaming pause" },
                    mb(budget),
                    mb(self.used()),
                    mb(lowered),
                    if budget > lowered { " as the use falls" } else { "" }
                );
            }
            let to = if budget < lowered { lowered } else { repaid(budget, lowered, self.used()) };
            if to != budget {
                self.set_budget(to);
                if budget > lowered && to == lowered && (needed::say_back() || said != 0) {
                    tracing::info!("streamed memory: the budget lent is back at {} MB", mb(lowered));
                }
            }
            return Pause::Off;
        }
        let (look, room) = crate::cardmem::room();
        // With no figures of the card: blind, unless lent past the card's room anyway.
        let room = match room {
            Some(room) => room,
            None if loan_past_room() => 0,
            None => return Pause::Blind,
        };
        let ceiling = self.pause_ceiling(look, room);
        let used = self.used();
        if PAUSE_SAID.fetch_or(SAID_PAUSE, Relaxed) & SAID_PAUSE == 0 {
            tracing::info!(
                used_mb = mb(used),
                budget_mb = mb(budget),
                ceiling_mb = mb(ceiling),
                card_room_mb = mb(room),
                past_room = loan_past_room(),
                "streamed memory: the title holds the game for the streaming around a point"
            );
        }
        // In 64 KiB, as every budget: the ceiling down to one, the use up.
        let held = (ceiling & !0xFFFF).max(used.saturating_add(0xFFFF) & !0xFFFF);
        if budget > held {
            self.set_budget(held);
            if held < lowered && PAUSE_SAID.fetch_or(SAID_HELD, Relaxed) & SAID_HELD == 0 {
                tracing::info!(
                    card_room_mb = mb(room),
                    "streamed memory: the title holds the game for the streaming around a point with {} MB of its \
                     pool in use: its budget stands at {} MB in this pause, under the {} MB asked for, so that the \
                     pool does not grow past the card's room",
                    mb(used),
                    mb(held),
                    mb(lowered)
                );
            }
        }
        Pause::Held { ceiling, room }
    }
}

/// The title's streamed pool: in use and its budget, in bytes, read without its lock.
pub(crate) fn pool_now() -> Option<(u64, u64)> {
    TITLE.get().map(|t| (t.used(), t.budget()))
}

/// The front end calls this right before the title's once-a-frame check of a
/// starved pool (`xmem_stream_pressure_frame_update_q`), on its thread: in the
/// streaming pause the budget is raised first ([`Locked::lend_before_check`];
/// module comment, **The loan**). Nothing where no budget was lowered or none
/// is lent.
pub fn before_pressure_check() {
    if LOWERED.load(Relaxed) == 0 {
        return;
    }
    let t = Locked::take();
    // Out of the pause only to end one that was held: the budget goes back, and
    // the next pause is a new one, with no hand-out in between too.
    if !t.streaming_pause() && CEILING.load(Relaxed) == 0 {
        return;
    }
    if let Pause::Held { ceiling, room } = t.settle() {
        t.lend_before_check(ceiling, room);
    }
}

/// The title's streaming pause as a settle found it ([`Locked::settle`]):
/// what a loan is decided by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pause {
    /// No budget lowered, or no streaming pause held: nothing is lent.
    Off,
    /// The pause held, with no figures of the card: nothing is lent or held.
    Blind,
    /// The pause held, with the pool's `ceiling` ([`Locked::pause_ceiling`])
    /// that the budget was held to, and the card's `room` at its look.
    Held { ceiling: u64, room: u64 },
}

/// The most the pool may hold in a menu or on the map with its budget at `lowered`.
fn menu_ceiling(lowered: u64) -> u64 {
    lowered.saturating_add(MENU_LOAN).min(OWN.load(Relaxed))
}

/// Whether a hand-out of `asked` bytes is refused for the budget as the title's figures and the
/// layer's are at this moment, told without the title's lock: true only where the hand-out under
/// it ([`alloc_map_locked`]) would refuse it at its estimate, and its settles and its try for a
/// loan would change nothing. Anything else is false, and the hand-out goes the whole way.
///
/// Nothing is remembered from the refusal before, so nothing has to be told to forget it: memory
/// given back (by the layer or by the title's own code) is in the use read here, a budget raised
/// in the budget, and a pause, a menu or a new look at the card is read as a hand-out reads it.
/// What a small page's slots do is no part of it: the estimate never asks for them.
fn stays_refused(t: &Title, asked: u64) -> bool {
    let (used, budget) = (t.used(), t.budget());
    let Some(need) = used.checked_add(asked) else { return false };
    if limit::active(t).is_some() {
        return need > limit::load_cap(t);
    }
    if need <= budget {
        return false;
    }
    let lowered = LOWERED.load(Relaxed);
    if lowered == 0 {
        // Nothing to settle, nothing lent.
        return true;
    }
    let said = PAUSE_SAID.load(Relaxed);
    let ceiling = CEILING.load(Relaxed);
    if t.streaming_pause() {
        let (look, room) = crate::cardmem::room();
        if room.is_none() && !loan_past_room() {
            return said & SAID_BLIND != 0;
        }
        let known = ceiling != 0 && CEILING_LOOK.load(Relaxed) == look && said & SAID_PAUSE != 0;
        let held = (ceiling & !0xFFFF).max(used.saturating_add(0xFFFF) & !0xFFFF);
        return known && budget <= held && loan(used, asked, budget, ceiling).is_none();
    }
    let Some(menu) = in_menu_known() else { return false };
    let settled = match said {
        0 => budget >= lowered && repaid(budget, lowered, used) == budget,
        _ => budget >= lowered && said & SAID_MENU != 0 && menu,
    };
    let lends = menu && stream_loan_on() && loan(used, asked, budget, menu_ceiling(lowered)).is_some();
    ceiling == 0 && settled && !lends && needed::lends(used, asked).is_none()
}

/// The budget a hand-out of `asked` bytes raises the pool's to while the
/// title holds its streaming pause, with `used` in use: enough for it and
/// [`LOAN_STEP`] more, never under `budget`, and never over `ceiling`, not
/// even where `budget` stands over it (review on #2203: it comes down to the
/// ceiling); `None` where the hand-out would not fit under `ceiling` (it is
/// refused). Multiples of 64 KiB, as the title counts its use: the ceiling
/// is taken down to one first, so a loan is never rounded under what it
/// lends for.
fn loan(used: u64, asked: u64, budget: u64, ceiling: u64) -> Option<u64> {
    let ceiling = ceiling & !0xFFFF;
    let need = used.checked_add(asked)?;
    (need <= ceiling).then(|| (need.saturating_add(LOAN_STEP) & !0xFFFF).max(budget).min(ceiling))
}

/// The most the pool may hold in a streaming pause, at a look at the card:
/// what it holds (`used`, the title's count of all its pages, of the CPU's
/// chunks and of the GPU's) and as much more as the card has `room` for
/// under its target, at most the title's `own` budget; never under `used`,
/// so no page held is taken from the pool. The room is the card's free
/// memory past everything on it, the GPU-backed part of the pool included,
/// so it is added to the use. Never to the budget: the part of the budget
/// over the use holds nothing, on the card or anywhere. A hand-out's kind
/// is not known when the budget is raised for the next ones, so all growth
/// is counted against the room, though the CPU's chunks take none of it.
/// With no figures from the system (`room` `None`) nothing past `used`.
fn loan_ceiling(used: u64, own: u64, room: Option<u64>) -> u64 {
    let Some(room) = room else { return used };
    (own.min(used.saturating_add(room)) & !0xFFFF).max(used)
}

/// The ceiling of a streaming pause at a look at the card ([`loan_ceiling`]);
/// with `past_room` ([`loan_past_room`]) the title's `own` budget whatever
/// the card's room: the title is held until its streaming is done, and a
/// pool kept under its use and the card's room leaves it held until its own
/// deadlock check ends the game. Past the room the system moves other card
/// memory out (a slower frame), which is what the game would have had.
fn pause_ceiling_for(used: u64, own: u64, room: Option<u64>, past_room: bool) -> u64 {
    let by_room = loan_ceiling(used, own, room);
    if past_room { by_room.max(own & !0xFFFF) } else { by_room }
}

/// The budget once the streaming pause is over, with `used` in use: down
/// to the use (in 64 KiB) or to the `lowered` one, whichever is more, and
/// never up.
fn repaid(budget: u64, lowered: u64, used: u64) -> u64 {
    budget.min(lowered.max(used.saturating_add(0xFFFF) & !0xFFFF))
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are
/// handed out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
    /// Slots given back that a storage read still writes: no owner, and not
    /// handed out until it does not ([`State::settle_slots`]).
    resting: u16,
}

impl Small {
    /// The slots that cannot be handed out.
    fn taken(self) -> u16 {
        self.used | self.resting
    }
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at % (1 << k) == 0 && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// The small pages with resting slots ([`Small::resting`]), by class.
    resting_small: [BTreeSet<u32>; 2],
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            resting_small: Default::default(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes `[at, at + len)`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, at: usize, len: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(at, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(self.address(page), PAGE << order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// The resting blocks whose reads are done go back to the free ones.
    fn settle(&mut self) {
        if self.resting.is_empty() {
            return;
        }
        let resting = std::mem::take(&mut self.resting);
        for (page, order, committed) in resting {
            if self.written(self.address(page), PAGE << order) {
                self.resting.push((page, order, committed));
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = larp_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // (The title asks for the same pages again and again until it has
        // them: by the rule.)
        if !crate::shortmem::may_ask(crate::shortmem::Of::Arena, len as u64) {
            return false;
        }
        // SAFETY: inside the arena's reservation, which is ours.
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            let error = std::io::Error::last_os_error();
            let code = windows::core::HRESULT::from_win32(error.raw_os_error().unwrap_or(0) as u32);
            crate::shortmem::refused(crate::shortmem::Of::Arena, len as u64, &code.into());
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = error.to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        crate::shortmem::granted(crate::shortmem::Of::Arena, len as u64);
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system. Refused (said): they stay
    /// committed and counted, a later hand-out's commit finds them so, and
    /// the count of committed bytes runs high by them from then on.
    fn decommit(&self, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = larp_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give`, `settle`).
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            add(REFUSED_ROOM, 1);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind || (PAGE << b.order) < round64k(bytes) as usize {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        // The buffers whose memory lies in it have their pieces released, and the
        // ray-tracing structures named in it end.
        crate::pieces::released(address, PAGE << b.order);
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let run = longest_free(s.taken()).1 as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// Which of the slots in `mask` of the small page at `page` a storage read
    /// still writes: asked for their span first, by the slot where it is met.
    fn written_slots(&self, page: u32, mask: u16) -> u16 {
        let base = self.address(page);
        let (first, end) = (mask.trailing_zeros() as usize, 16 - mask.leading_zeros() as usize);
        if mask == 0 || !self.written(base + first * SLOT, (end - first) * SLOT) {
            return 0;
        }
        (first..end)
            .filter(|&i| mask >> i & 1 != 0 && self.written(base + i * SLOT, SLOT))
            .fold(0, |m, i| m | 1 << i)
    }

    /// The resting slots of a class whose reads are done are free again.
    fn settle_slots(&mut self, gpu: bool) {
        for page in self.resting_small[usize::from(gpu)].clone() {
            let mut s = self.small[&page];
            let still = self.written_slots(page, s.resting);
            if still != s.resting {
                s.resting = still;
                self.set_small(page, s);
            }
            if still == 0 {
                self.resting_small[usize::from(gpu)].remove(&page);
            }
        }
    }

    /// The first small page of the class with `n` free slots in a row.
    fn page_with(&self, n: u32, gpu: bool) -> Option<u32> {
        self.runs[usize::from(gpu)][n as usize..].iter().filter_map(|pages| pages.first().copied()).min()
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots(&mut self, t: &Locked, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let mut found = self.page_with(n, gpu);
            if found.is_none() && !self.resting_small[usize::from(gpu)].is_empty() {
                self.settle_slots(gpu);
                found = self.page_with(n, gpu);
            }
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.taken(), n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        // At or past it: a budget stepping back from a loan stands at the
        // use, never under it ([`repaid`]), but no small page may take the
        // use past it.
        if t.used() >= t.budget() && !t.lend(PAGE as u64) {
            add(REFUSED_BUDGET, 1);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            add(REFUSED_ROOM, 1);
            return None;
        }
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16, resting: 0 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    fn unslot(&mut self, t: &Locked, address: usize, n: u32, what: &str) {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || address % SLOT != 0 {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX, resting: 0 });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return;
        }
        s.used &= !mask;
        // The buffers whose memory lies in the slots have their pieces
        // released, and the ray-tracing structures named in them end.
        crate::pieces::released(address, (n as usize) << 12);
        crate::rt::released(address, (n as usize) << 12);
        if s.used != 0 {
            let written = self.written_slots(page, mask);
            if written != 0 {
                s.resting |= written;
                self.resting_small[usize::from(s.gpu)].insert(page);
                add(RESTED_SLOTS, u64::from(written.count_ones()));
            }
            self.set_small(page, s);
            return;
        }
        // The whole page is asked about below, its resting slots with it.
        self.resting_small[usize::from(s.gpu)].remove(&page);
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        crate::texevents::unmapped(at, PAGE);
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
pub unsafe fn alloc_map(map: *mut u8) -> bool {
    // This thread was refused last: a retry that would be refused again leaves the title's lock to
    // the threads that give memory back. (A first try takes it, whatever the figures say.)
    // SAFETY: by the contract.
    if REFUSAL_STREAK.get().1 != 0 && stays_refused(title(), unsafe { estimate(map) }) {
        title().starve();
        needed::refused_here();
        RETRIES.0.fetch_add(1, Relaxed);
        refused();
        return false;
    }
    let t = Locked::take();
    // SAFETY: by the contract.
    let done = unsafe { alloc_map_locked(&t, map) };
    // However the hand-out ended, the title gets its lock back with the
    // budget settled by the pause and the card's room as they are now: a
    // look or a change of the pause that came while it ran, or loans taken
    // back, are not left to the next hand-out or release (review on #2203).
    t.settle();
    drop(t);
    if done {
        REFUSAL_STREAK.set((0, 0));
    } else {
        refused();
    }
    done
}

/// A hand-out was refused on this thread: counted in its streak, and past a burst of them its
/// core goes to whoever is ready, out of the title's lock.
fn refused() {
    if past_refusal_burst(GIVEN_BACK.load(Relaxed)) {
        std::thread::yield_now();
    }
}

/// Retries refused without the title's lock since the frame line last took them ([`line`]): on a
/// cache line of its own, as the threads that count here do nothing else.
static RETRIES: Alone = Alone(AtomicU64::new(0));

#[repr(align(64))]
struct Alone(AtomicU64);

/// Releases of maps so far ([`free_map`]): a refused thread's streak starts
/// again after one, as something may fit now ([`past_refusal_burst`]).
static GIVEN_BACK: AtomicU64 = AtomicU64::new(0);

/// Refusals in a row a thread retries at full speed before it yields its core
/// after each ([`alloc_map`]): a short run is the title trying a smaller detail
/// level, and goes back at once.
const REFUSAL_BURST: u32 = 16;

thread_local! {
    /// This thread's refusals in a row, and [`GIVEN_BACK`] at the last one.
    static REFUSAL_STREAK: std::cell::Cell<(u64, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Counts a refused hand-out on this thread; true past [`REFUSAL_BURST`] in a row
/// with no map released in between. With the streamed pool full, the title's
/// streaming threads (its frame thread among them) try refused hand-outs again in
/// a tight loop, each try taking a core from the threads
/// that would give memory back (and the title's pager lock, but for [`stays_refused`]). A yield returns at once when nothing else is
/// ready and never sleeps out a timer tick, so the frame thread is not held
/// (ka1qux/clancy-larp 920c68e; the same bound in vodka, Larp-Navi and larp).
fn past_refusal_burst(given_back: u64) -> bool {
    let (seen, streak) = REFUSAL_STREAK.get();
    let streak = if streak == 0 || seen != given_back { 1 } else { streak.saturating_add(1) };
    REFUSAL_STREAK.set((given_back, streak));
    streak > REFUSAL_BURST
}

/// The title's estimate of what `map` takes, before any hand-out: blocks by their 64 KiB, the
/// slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
/// KiB pages they would fill together.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn estimate(map: *mut u8) -> u64 {
    // SAFETY: the map's header, by the contract.
    let count = unsafe { usize::from(map.read()) + usize::from(map.add(1).read()) };
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        // SAFETY: the map's chunks.
        let s = unsafe { chunk(map, i).add(2).read_unaligned() };
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000))
}

/// [`alloc_map`] under the title's lock, `t`.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn alloc_map_locked(t: &Locked, map: *mut u8) -> bool {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // SAFETY: as above.
    let total = unsafe { estimate(map) };
    t.settle();
    // As the budget stands before any loan of this map's (for the map, or
    // for a new small page of it): a map refused after them takes them back.
    let before = t.loans();
    // With a limit on texture detail what is free under the budget is the textures'.
    let ask = limit::active(t).is_some() || t.used().wrapping_add(total) > t.budget();
    if ask && !t.lend(total) {
        t.starve();
        needed::refused_here();
        add(REFUSED_BUDGET, 1);
        return false;
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        t.unlend(before);
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return false;
    };
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG {
            st.slots(t, slots_for(s), gpu)
        } else {
            st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu })
        };
        let Some(at) = at else { break };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                st.unslot(t, at, slots_for(s), "a refused map's hand-out back");
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        // Nothing of the map stays handed out (the title's count is back
        // where it was), and nothing it was lent stays lent, in the pause or
        // out of it (`settle` keeps a loan through the pause).
        t.unlend(before);
        add(REFUSED_MAPS, 1);
        return false;
    }
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().wrapping_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    true
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(map: *mut u8) {
    let t = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        trim(st, &t, at, size, kept);
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            st.unslot(&t, at, slots_for(size), "a map's small chunk");
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().wrapping_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            crate::texevents::unmapped(at, bytes as usize);
        }
    }
    t.settle();
    // Refused threads start their streak again: something may fit now.
    GIVEN_BACK.fetch_add(1, Relaxed);
    needed::wake();
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
fn trim(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16) {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        if b.order != 0 || gone != 0 {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return;
        }
        if kept & 0xF != 0 {
            st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim");
        }
        return;
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk");
    }
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
/// Slots given back under a read ([`Small::resting`]).
const RESTED_SLOTS: usize = 27;
const COUNTS: usize = 28;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// Refusals not said yet, for the budget, for room and of those for the budget the retries
/// refused without the title's lock, and when the last line went out ([`say_refused`]).
static UNSAID: Mutex<([u64; 3], Option<std::time::Instant>)> = Mutex::new(([0; 3], None));

/// Hand-outs refused since the last report, said as the first one comes and
/// then at most once a minute: a player's log otherwise cannot show that the
/// pool was held at its budget (after Darner 950729da). The title asks again
/// for what it was refused, so the counts are tries, not loads.
fn say_refused(budget: u64, room: u64, no_lock: u64) {
    let mut unsaid = UNSAID.lock().unwrap_or_else(|e| e.into_inner());
    unsaid.0[0] += budget;
    unsaid.0[1] += room;
    unsaid.0[2] += no_lock;
    let [for_budget, for_room, without_lock] = unsaid.0;
    if for_budget + for_room == 0 || unsaid.1.is_some_and(|at| at.elapsed().as_secs() < 60) {
        return;
    }
    *unsaid = ([0; 3], Some(std::time::Instant::now()));
    drop(unsaid);
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    let (used, now) = unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) };
    let [detail_mb, share_mb, ceiling_mb, left_out, naps] = needed::figures();
    tracing::info!(
        for_budget,
        for_room,
        without_lock,
        in_use_mb = used >> 20,
        budget_mb = now >> 20,
        title_mb = OWN.load(Relaxed) >> 20,
        in_menu = in_menu(),
        loans = LOANS.load(Relaxed),
        detail_mb,
        share_mb,
        ceiling_mb,
        left_out,
        naps,
        by_source = needed::refused_by_source(),
        waited = needed::waited_by_kind(),
        "streamed memory: hand-outs refused since the last such line (tries, said at most once a minute; waited: the \
         kind of load, how many waited, the longest wait in seconds, how many wait now)"
    );
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let mut sums: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let retries = RETRIES.0.swap(0, Relaxed);
    sums[REFUSED_BUDGET] += retries;
    say_refused(sums[REFUSED_BUDGET], sums[REFUSED_ROOM], retries);
    let c = sums.map(|n| n as f64 / frames);
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting) = state().as_ref().map_or((0, 0), |s| (s.counted, s.resting.len()));
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    let (used, budget) =
        unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) };
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}), slots {:.2}; now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them); {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        c[RESTED_SLOTS],
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

/// Whether the budget is lent while the title waits on its streaming pause
/// (`LARP_STREAM_LOAN`, on unless `0` or `off`): the title's own deadlock
/// check (`int3` at +0x2279daa) ends the game when the lowered budget of an
/// 8 GB card leaves the pool full of what it may not give back while the
/// game is held for streaming.
fn stream_loan_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("LARP_STREAM_LOAN").ok().is_some_and(|v| {
            let v = v.trim();
            v == "0" || v.eq_ignore_ascii_case("off")
        });
        !off
    })
}

/// Whether a streaming pause lends past the card's room, up to the title's
/// own budget (`LARP_STREAM_LOAN_PAST_ROOM`, on unless `0` or `off`).
/// Players' logs (RX 9060 XT 8 GB, 1.5.0): the card full, the pause's ceiling
/// was the pool's use (card_room_mb=0), the budget stood under it, no loan
/// was made, and loading a save ended in the title's deadlock check
/// (0x80000003 at +0x2279daa). Off in tests unless a test turns it on.
fn loan_past_room() -> bool {
    #[cfg(test)]
    {
        tests::PAST_ROOM.get()
    }
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let off = std::env::var("LARP_STREAM_LOAN_PAST_ROOM").ok().is_some_and(|v| {
                let v = v.trim();
                v == "0" || v.eq_ignore_ascii_case("off")
            });
            !off
        })
    }
}

#[cfg(test)]
mod budget_tests {
    use super::auto_budget_mb;

    #[test]
    fn auto_budget_by_the_cards_own_memory() {
        use crate::console::Console::{SeriesS, SeriesX};
        let mb = |dedicated| {
            let (s, x) = (auto_budget_mb(dedicated, SeriesS).0, auto_budget_mb(dedicated, SeriesX).0);
            assert!(x <= s, "a Series X fills the card sooner");
            if dedicated <= 11 * 1024 {
                assert_eq!(s, x);
            }
            s
        };
        // The RX 5700 XT's 8150 MB, and other 8 GB cards: today's 3000.
        assert_eq!(mb(8150), 3000);
        assert_eq!(mb(8192), 3000);
        assert_eq!(mb(7 * 1024), 3000);
        // Larger cards: up to what the title asks (3977 as a Series S, 6236 as a Series X), and
        // never so much that the card fills: a 12 GB one (12272 MB as it says) has the Series S's.
        assert!([12_272, 16_304, 32_573].map(mb).iter().all(|&mb| mb >= 3977));
        assert_eq!([10 * 1024, 11 * 1024].map(mb), [3000; 2]);
        let x = |dedicated| auto_budget_mb(dedicated, SeriesX).0;
        assert_eq!([12_272, 16_304].map(x), [3000, 4456]);
        assert!([20 * 1024, 24 * 1024, 32_479].map(x).iter().all(|&mb| mb >= 6236));
        // 6 GB cards.
        assert_eq!([7 * 1024 - 1, 6144, 6128, 5 * 1024].map(mb), [2500; 4]);
        // 4 GB cards and below.
        assert_eq!([5 * 1024 - 1, 4096, 2048, 1].map(mb), [1500; 4]);
        // Not known: as before.
        assert_eq!(mb(0), 3000);
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::{REFUSAL_BURST, REFUSAL_STREAK, past_refusal_burst};

    #[test]
    fn refusals_past_a_burst_yield_until_memory_comes_back() {
        REFUSAL_STREAK.set((0, 0));
        assert!((0..REFUSAL_BURST).all(|_| !past_refusal_burst(7)));
        assert!(past_refusal_burst(7));
        assert!(past_refusal_burst(7));
        // A release since the last refusal: a new burst.
        assert!(!past_refusal_burst(8));
        assert!((1..REFUSAL_BURST).all(|_| !past_refusal_burst(8)));
        assert!(past_refusal_burst(8));
        // A hand-out that succeeded ends the streak.
        REFUSAL_STREAK.set((0, 0));
        assert!(!past_refusal_burst(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    thread_local! {
        /// [`loan_past_room`] for this test thread.
        pub(super) static PAST_ROOM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn past_the_room_a_pause_may_reach_the_titles_own_budget() {
        let mb = |n: u64| n << 20;
        // The players' log: 2377 MB in use, no room on the card, 3977 MB the title's own.
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), Some(0), false), mb(2377));
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), Some(0), true), mb(3977));
        // Room enough: the same either way.
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), Some(mb(4000)), true), mb(3977));
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), Some(mb(500)), false), mb(2877));
        // No figures of the card: the use alone, or the title's own past the room.
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), None, false), mb(2377));
        assert_eq!(pause_ceiling_for(mb(2377), mb(3977), None, true), mb(3977));
        // Never under the use.
        assert_eq!(pause_ceiling_for(mb(4100), mb(3977), Some(0), true), mb(4100));
    }

    pub(super) const MIB: u64 = 1 << 20;

    #[test]
    fn a_loan_fits_the_hand_out_and_a_step_up_to_the_ceiling() {
        // The pool full at a budget of 2000 MB (#1523): a hand-out of 4 MB
        // raises it by what it needs and the step.
        assert_eq!(loan(2000 * MIB, 4 * MIB, 2000 * MIB, 3977 * MIB), Some(2068 * MIB));
        // Near the ceiling: up to it and no further.
        assert_eq!(loan(3950 * MIB, 4 * MIB, 3950 * MIB, 3977 * MIB), Some(3977 * MIB));
        // Past it: refused, as with no loan.
        assert_eq!(loan(3975 * MIB, 4 * MIB, 3975 * MIB, 3977 * MIB), None);
        // Never under the budget.
        assert_eq!(loan(2000 * MIB, 4 * MIB, 3000 * MIB, 3977 * MIB), Some(3000 * MIB));
        // A garbage estimate that overflows is refused.
        assert_eq!(loan(u64::MAX, 1, 0, u64::MAX), None);
        // Review on 487fafd (#2203): a budget over the ceiling (a new look
        // lowered it), with a hand-out that fits under the ceiling: the
        // ceiling, never the budget over it.
        assert_eq!(loan(2000 * MIB, 64 * MIB, 2164 * MIB, 2100 * MIB), Some(2100 * MIB));
        // And past the ceiling, refused.
        assert_eq!(loan(2000 * MIB, 200 * MIB, 2164 * MIB, 2100 * MIB), None);
        // A use and a ceiling off the title's 64 KiB: the ceiling is taken
        // down to 64 KiB first, so a hand-out between the two is refused,
        // never lent a budget rounded under it.
        let k64 = 64 << 10;
        assert_eq!(loan(2000 * MIB + k64 / 2, k64, 2000 * MIB, 2000 * MIB + 7 * k64 / 4), None);
        assert_eq!(loan(2000 * MIB, k64, 2000 * MIB, 2000 * MIB + k64 + 1), Some(2000 * MIB + k64));
    }

    #[test]
    fn the_ceiling_is_the_use_and_the_cards_room_never_the_budget() {
        // #2216: a budget of 2000 MB with 1500 MB in use and 500 MB of room
        // on the card may hold 2000 MB, not the budget and the room (2500).
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(500 * MIB)), 2000 * MIB);
        // The review's second case: with 100 MB of room, 1600 MB, not 2100.
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(100 * MIB)), 1600 * MIB);
        assert_eq!(loan_ceiling(2000 * MIB, 3977 * MIB, Some(700 * MIB)), 2700 * MIB);
        // At most the title's own budget.
        assert_eq!(loan_ceiling(3000 * MIB, 3977 * MIB, Some(2000 * MIB)), 3977 * MIB);
        // No room: what is held, all of it (the CPU's chunks with the GPU's).
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(0)), 1500 * MIB);
        // A use past the title's budget is kept, never cut under.
        assert_eq!(loan_ceiling(4000 * MIB, 3977 * MIB, Some(0)), 4000 * MIB);
        // No figures from the system: nothing past what is held.
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, None), 1500 * MIB);
    }

    #[test]
    fn a_budget_lent_steps_back_with_the_use_and_never_under_it() {
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB), 2500 * MIB);
        // The use in 64 KiB, as the title counts it.
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB + 1), 2500 * MIB + 0x10000);
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 1800 * MIB), 2000 * MIB);
        // Never up.
        assert_eq!(repaid(2500 * MIB, 2000 * MIB, 2600 * MIB), 2500 * MIB);
        assert_eq!(repaid(2000 * MIB, 2000 * MIB, 2600 * MIB), 2000 * MIB);
    }

    // A title of statics for the tests that take its lock: its counters,
    // budgets and pause byte, and lock functions that do nothing. Those
    // tests run one at a time ([`title_of_statics`]) and set what they read.
    static T_USED: AtomicU64 = AtomicU64::new(0);
    static T_BUDGET: AtomicU64 = AtomicU64::new(0);
    static T_STARVED: AtomicU8 = AtomicU8::new(0);
    static T_PEAK: AtomicU64 = AtomicU64::new(0);
    static T_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];
    pub(super) static T_PAUSE: AtomicU8 = AtomicU8::new(0);
    /// Whether the title is in a menu ([`in_menu`]).
    pub(super) static T_MENU: AtomicBool = AtomicBool::new(false);
    /// The title memory a storage read still writes: start and length.
    static T_READ: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
    static SERIAL: Mutex<()> = Mutex::new(());

    thread_local! {
        /// What a test does as the next loan starts ([`Locked::lend`]), once:
        /// a look at the card or a change of the pause that comes between a
        /// hand-out's settle and its loan.
        static AT_LEND: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// As a loan starts: what a test set for it ([`AT_LEND`]).
    pub(super) fn at_lend() {
        if let Some(f) = AT_LEND.with(|a| a.borrow_mut().take()) {
            f();
        }
    }

    /// `f` runs as the next loan starts, and only then.
    fn at_next_lend(f: impl FnOnce() + 'static) {
        AT_LEND.with(|a| *a.borrow_mut() = Some(Box::new(f)));
    }

    /// Takes back what no loan ran ([`at_next_lend`]); whether there was any.
    fn unarm_lend() -> bool {
        AT_LEND.with(|a| a.borrow_mut().take()).is_some()
    }

    /// Installs the title of statics (once), holds the tests that use it
    /// one at a time, and sets its pool at `used` of a budget lowered to
    /// `lowered` from 3977 MB, out of any pause, with nothing lent, and a
    /// look at the card that gives 4 GiB of room.
    pub(super) fn title_of_statics(used: u64, lowered: u64) -> std::sync::MutexGuard<'static, ()> {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        extern "system" fn nothing(_: usize) {}
        let _ = TITLE.set(Title {
            lock: 0,
            lock_fn: nothing as *const () as usize,
            unlock_fn: nothing as *const () as usize,
            used: T_USED.as_ptr() as usize,
            budget: T_BUDGET.as_ptr() as usize,
            starved: T_STARVED.as_ptr() as usize,
            peak: T_PEAK.as_ptr() as usize,
            categories: T_CATEGORIES.as_ptr() as usize,
            pause: T_PAUSE.as_ptr() as usize,
        });
        T_USED.store(used, Relaxed);
        T_BUDGET.store(lowered, Relaxed);
        T_STARVED.store(0, Relaxed);
        T_PAUSE.store(0, Relaxed);
        T_MENU.store(false, Relaxed);
        T_READ[1].store(0, Relaxed);
        let _ = IN_FLIGHT.set(|at, len| {
            let (read, bytes) = (T_READ[0].load(Relaxed), T_READ[1].load(Relaxed));
            at < read + bytes && read < at + len
        });
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(lowered, Relaxed);
        CEILING.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        unarm_lend();
        limit::tests::clear();
        crate::cardmem::set_room(Some(4096 * MIB));
        serial
    }

    /// A thread refused for the budget over and over counts its refusals in a row, past the
    /// burst it yields after each, and a release starts the streak again.
    #[test]
    fn refused_hand_outs_yield_past_the_burst_and_a_release_starts_the_streak_again() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        REFUSAL_STREAK.set((0, 0));
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        let mut refuse = || assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        for n in 1..=REFUSAL_BURST + 3 {
            refuse();
            assert_eq!(REFUSAL_STREAK.get().1, n);
        }
        assert!(past_refusal_burst(GIVEN_BACK.load(Relaxed)));
        // A release: the next refusal is the first of a new streak, and yields nothing.
        GIVEN_BACK.fetch_add(1, Relaxed);
        refuse();
        assert_eq!(REFUSAL_STREAK.get().1, 1);
        assert!(!past_refusal_burst(GIVEN_BACK.load(Relaxed)));
        REFUSAL_STREAK.set((0, 0));
    }

    #[test]
    fn only_the_streaming_pause_lends_and_the_loan_is_repaid_after_it() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        let t = Locked::take();

        // While the game runs, the lowered budget refuses as before.
        assert!(!t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        // Another kind of pause alone lends nothing.
        T_PAUSE.store(1, Relaxed);
        assert!(!t.lend(4 * MIB));
        // The streaming pause (alone or with the other) lends.
        T_PAUSE.store(STREAMING_PAUSE | 1, Relaxed);
        assert!(t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB);
        assert_eq!(CEILING.load(Relaxed), 3977 * MIB);
        T_USED.store(2004 * MIB, Relaxed);
        // In the pause nothing is repaid.
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB);
        // Over: back to the use, then to the lowered budget as it falls.
        T_PAUSE.store(0, Relaxed);
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(T_BUDGET.load(Relaxed), 2004 * MIB);
        T_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        // With no budget lowered nothing is lent.
        LOWERED.store(0, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        T_USED.store(2000 * MIB, Relaxed);
        assert!(!t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// The title's check of a starved pool at title+0x2279a30, as its code has
    /// it, with the pressure levels at their highest and nothing to give back.
    #[derive(Default)]
    struct PressureCheck {
        /// Starved frames in a row with nothing to give back (+0xdf0).
        stuck: u32,
        /// The requests it watches at its last look (+0xdf8).
        watched: u32,
    }

    impl PressureCheck {
        /// A frame's check with `watched` requests open and none moved; true
        /// where the title breaks into the debugger.
        fn frame(&mut self, watched: u32) -> bool {
            if T_STARVED.swap(0, Relaxed) == 0 {
                *self = PressureCheck::default();
                return false;
            }
            let mut breaks = false;
            if self.stuck >= 3 {
                let last = std::mem::replace(&mut self.watched, watched);
                breaks = (last != 0 || watched == 0) && watched >= last && T_PAUSE.load(Relaxed) > 1;
            }
            self.stuck += 1;
            breaks
        }
    }

    /// Players' logs: the pool full (1999 of 2000 MB) and refused for a while
    /// as the pause begins. The title's first check in it breaks on a refusal
    /// from before it, even with a loan made since; with the budget raised
    /// before the check it does not, then or later in the pause.
    #[test]
    fn a_pause_that_begins_at_a_full_pool_passes_the_titles_check() {
        for lent_first in [false, true] {
            for helped in [false, true] {
                let _serial = title_of_statics(1999 * MIB, 2000 * MIB);
                PAST_ROOM.set(true);
                crate::cardmem::set_room(Some(0));
                let mut check = PressureCheck::default();
                let refuse = || {
                    let t = Locked::take();
                    if !t.lend(4 * MIB) {
                        t.starve();
                    }
                };
                for _ in 0..10 {
                    refuse();
                    before_pressure_check();
                    assert!(!check.frame(2000), "in play the title copes by its own means");
                    assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB, "nothing is lent in play");
                }
                refuse();
                T_PAUSE.store(STREAMING_PAUSE, Relaxed);
                if lent_first {
                    refuse();
                    assert!(T_BUDGET.load(Relaxed) > 2000 * MIB);
                }
                if !helped {
                    assert!(check.frame(2000), "the players' crash");
                    PAST_ROOM.set(false);
                    continue;
                }
                before_pressure_check();
                assert!(T_BUDGET.load(Relaxed) >= T_USED.load(Relaxed) + LOAN_STEP);
                assert!(!check.frame(2000));
                // The title's own reservations, refused at the budget by the
                // title itself, go through at the next frame.
                for _ in 0..40 {
                    let (used, budget) = (T_USED.load(Relaxed), T_BUDGET.load(Relaxed));
                    if used + 40 * MIB <= budget {
                        T_USED.store(used + 40 * MIB, Relaxed);
                    } else {
                        T_STARVED.store(1, Relaxed);
                    }
                    before_pressure_check();
                    assert!(!check.frame(2000));
                }
                assert!(T_USED.load(Relaxed) > 3500 * MIB && T_BUDGET.load(Relaxed) <= 3977 * MIB);
                // Over: back to the use at the next check, with no hand-out.
                T_USED.store(2100 * MIB, Relaxed);
                T_PAUSE.store(0, Relaxed);
                before_pressure_check();
                assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB);
                assert_eq!((CEILING.load(Relaxed), PAUSE_SAID.load(Relaxed)), (0, 0));
                T_USED.store(1900 * MIB, Relaxed);
                Locked::take().settle();
                assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
                PAST_ROOM.set(false);
            }
        }
    }

    /// Players' logs: the pool fills well into the pause, and the title's own
    /// reservations are refused at the budget by the title itself, with no
    /// hand-out of the layer's there to lend for them: once with nothing lent
    /// (1896 MB as the pause began, 1999 of 2000 as it broke), once after a
    /// loan (2389 MB in use). With the budget raised before each check they go
    /// through, up to the title's own budget.
    #[test]
    fn a_pool_that_fills_later_in_the_pause_passes_the_titles_check() {
        for (start, full, lent) in [(1896, 2000, false), (1999, 2389, true)] {
            for helped in [false, true] {
                let _serial = title_of_statics(start * MIB, 2000 * MIB);
                PAST_ROOM.set(true);
                crate::cardmem::set_room(Some(0));
                T_PAUSE.store(STREAMING_PAUSE, Relaxed);
                let mut check = PressureCheck::default();
                let mut frame = || {
                    if helped {
                        before_pressure_check();
                    }
                    check.frame(5334)
                };
                assert!(!frame());
                // The hand-outs fill it, with loans of their own past the lowered budget.
                while T_USED.load(Relaxed) + MIB <= full * MIB {
                    let t = Locked::take();
                    assert!(t.lend(MIB));
                    T_USED.fetch_add(MIB, Relaxed);
                    drop(t);
                    assert!(!frame());
                }
                assert_eq!(LOANS.load(Relaxed) > 0, lent || helped);
                // Then only the title's own reservations, larger than what is free.
                let mut broke = false;
                let mut taken = 0;
                for _ in 0..40 {
                    let (used, budget) = (T_USED.load(Relaxed), T_BUDGET.load(Relaxed));
                    let asked = if helped { 32 * MIB } else { budget - used + MIB };
                    if used + asked <= budget {
                        T_USED.store(used + asked, Relaxed);
                        taken += 1;
                    } else {
                        T_STARVED.store(1, Relaxed);
                    }
                    broke |= frame();
                }
                assert_eq!(broke, !helped, "from {start} MB, helped {helped}");
                assert!(!helped || taken == 40, "{taken} reservations");
                assert!(T_BUDGET.load(Relaxed) <= 3977 * MIB);
                PAST_ROOM.set(false);
            }
        }
    }

    /// Where nothing can be lent the title's check stays as it is: its own
    /// budget in force, the ceiling reached, no figures of the card.
    #[test]
    fn before_the_titles_check_nothing_is_lent_past_the_ceiling_or_its_own_budget() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        let kept = |budget: u64| {
            T_STARVED.store(1, Relaxed);
            before_pressure_check();
            assert_eq!(T_STARVED.load(Relaxed), 1);
            assert_eq!(T_BUDGET.load(Relaxed), budget);
            assert_eq!(LOANS.load(Relaxed), 0);
        };
        LOWERED.store(0, Relaxed);
        kept(2000 * MIB);
        LOWERED.store(2000 * MIB, Relaxed);
        crate::cardmem::set_room(None);
        kept(2000 * MIB);
        crate::cardmem::set_room(Some(0));
        kept(2000 * MIB);
        // The title's own budget lent whole and full.
        CEILING.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 * MIB));
        T_USED.store(3977 * MIB, Relaxed);
        T_BUDGET.store(3977 * MIB, Relaxed);
        kept(3977 * MIB);
        // Half a pool in use: room enough, nothing to lend.
        CEILING.store(0, Relaxed);
        T_USED.store(1000 * MIB, Relaxed);
        T_BUDGET.store(2000 * MIB, Relaxed);
        T_STARVED.store(0, Relaxed);
        before_pressure_check();
        assert_eq!((T_BUDGET.load(Relaxed), LOANS.load(Relaxed)), (2000 * MIB, 0));
    }

    /// What a refused hand-out could change: the title's figures and the layer's.
    fn figures() -> [u64; 7] {
        [
            T_USED.load(Relaxed),
            T_BUDGET.load(Relaxed),
            CEILING.load(Relaxed),
            CEILING_LOOK.load(Relaxed),
            LOANS.load(Relaxed),
            PAUSE_SAID.load(Relaxed).into(),
            LOWERED.load(Relaxed),
        ]
    }

    /// Refuses `map` as a retry of this thread; whether it took the title's lock for it.
    fn refused_under_lock(map: &mut [u8]) -> bool {
        let before = RETRIES.0.load(Relaxed);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        RETRIES.0.load(Relaxed) == before
    }

    /// In every state of the budget, the pause, the menu and the card: a retry is refused without
    /// the lock only where the hand-out under it is refused and leaves every figure as it was, and
    /// once refused under it, a retry with nothing changed takes it no more.
    #[test]
    fn a_retry_without_the_lock_answers_as_the_hand_out_under_it() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let t = Locked::take();
        let (mut without, mut under) = (0, 0);
        for _ in 0..200_000 {
            let lowered = 2000 * MIB;
            LOWERED.store([lowered, lowered, lowered, 0][next(4) as usize], Relaxed);
            T_USED.store(1900 * MIB + next(8) * 80 * MIB + next(3) * 0x7000, Relaxed);
            T_BUDGET.store([lowered, T_USED.load(Relaxed) + 0xFFFF & !0xFFFF, 1900 * MIB + next(8) * 80 * MIB][next(3) as usize], Relaxed);
            T_PAUSE.store([0, 0, 1, STREAMING_PAUSE][next(4) as usize], Relaxed);
            T_MENU.store(next(2) == 0, Relaxed);
            PAUSE_SAID.store([0, 0, SAID_MENU, SAID_PAUSE, SAID_BLIND, SAID_PAUSE | SAID_MENU, next(32) as u8][next(7) as usize], Relaxed);
            CEILING.store([0, 0, 2100 * MIB, 2300 * MIB + 1][next(4) as usize], Relaxed);
            match next(4) {
                0 => crate::cardmem::set_room(None),
                1 => crate::cardmem::set_room(Some(0)),
                2 => crate::cardmem::set_room(Some(150 * MIB)),
                _ => crate::cardmem::set_card(6000 * MIB, 6000 * MIB, 400 * MIB),
            }
            CEILING_LOOK.store(crate::cardmem::room().0 - next(2), Relaxed);
            PAST_ROOM.set(next(3) == 0);
            needed::LOADING.set(
                [
                    None,
                    None,
                    Some(needed::Who::Script),
                    Some(needed::Who::Other),
                    Some(needed::Who::Screen),
                    Some(needed::Who::Late),
                ][next(6) as usize],
            );
            needed::IN_HEAPS.set(next(2) == 0);
            needed::tests::set_detail(next(4) * 200 * MIB);
            needed::SHARE.store(738 * MIB, Relaxed);
            let asked = (1 + next(6)) * [1, 100][next(2) as usize] * PAGE as u64;
            let refused = |t: &Locked| {
                t.settle();
                let refused = t.used() + asked > t.budget() && !t.lend(asked);
                if refused {
                    t.settle();
                }
                refused
            };
            let before = figures();
            let told = stays_refused(&t, asked);
            assert_eq!(figures(), before, "it only reads");
            let is = refused(&t);
            if told {
                assert!(is, "{before:?} asks {asked}");
                assert_eq!(figures(), before);
                without += 1;
            }
            if is {
                assert!(stays_refused(&t, asked), "a retry takes the lock again: {:?} asks {asked}", figures());
                under += 1;
            }
        }
        PAST_ROOM.set(false);
        needed::LOADING.set(None);
        needed::IN_HEAPS.set(false);
        needed::tests::set_detail(0);
        assert!(without > 10_000 && under > without, "{without} {under}");
    }

    /// The retry after each thing that can let a hand-out through takes the lock and gets it:
    /// memory given back, a budget raised, a menu opened, the streaming pause.
    #[test]
    fn the_next_retry_sees_what_lets_it_through() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 4 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 64 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 64));
        let mut held = map_of(&[4 * page]);
        // SAFETY: maps of the title's shape, the test's own for each call.
        let alloc = |map: &mut Vec<u8>| unsafe { alloc_map(map.as_mut_ptr()) };
        let free = |map: &mut Vec<u8>| unsafe { free_map(map.as_mut_ptr()) };
        let mut map = map_of(&[2 * page, 4096]);
        // Full: the first try takes the lock, the retries do not; the title is told each time.
        let full = |map: &mut Vec<u8>| {
            REFUSAL_STREAK.set((0, 0));
            assert!(refused_under_lock(map), "a first try takes the lock");
            for _ in 0..40 {
                T_STARVED.store(0, Relaxed);
                assert!(!refused_under_lock(map), "a retry takes none");
                assert_eq!(T_STARVED.load(Relaxed), 1);
            }
            assert_eq!(REFUSAL_STREAK.get().1, 41, "the streak goes on");
        };
        assert!(alloc(&mut held));
        full(&mut map);
        // Memory given back.
        free(&mut held);
        assert!(alloc(&mut map));
        free(&mut map);
        assert!(alloc(&mut held));
        full(&mut map);
        // Given back by the title's own code, which only its count tells.
        T_USED.fetch_sub(3 * page, Relaxed);
        assert!(alloc(&mut map));
        free(&mut map);
        T_USED.fetch_add(3 * page, Relaxed);
        full(&mut map);
        // A budget raised.
        T_BUDGET.store(8 * page, Relaxed);
        LOWERED.store(8 * page, Relaxed);
        assert!(alloc(&mut map));
        free(&mut map);
        T_BUDGET.store(4 * page, Relaxed);
        LOWERED.store(4 * page, Relaxed);
        full(&mut map);
        // A menu opened.
        T_MENU.store(true, Relaxed);
        assert!(alloc(&mut map));
        assert!(LOANS.load(Relaxed) > 0);
        free(&mut map);
        T_MENU.store(false, Relaxed);
        full(&mut map);
        // The title holds the game for the streaming.
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        assert!(alloc(&mut map));
        free(&mut map);
        T_PAUSE.store(0, Relaxed);
        free(&mut held);
        REFUSAL_STREAK.set((0, 0));
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A small map refused because a read still writes the only free slots gets them at the next
    /// retry once the read is done: a refusal for room is never answered without the lock.
    #[test]
    fn the_next_retry_sees_slots_settled() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _serial = title_of_statics(0, 2000 * MIB);
        // SAFETY: a new reservation of one page, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 1));
        // SAFETY: maps of the title's shape, the test's own for each call.
        let alloc = |map: &mut Vec<u8>| unsafe { alloc_map(map.as_mut_ptr()) };
        let free = |map: &mut Vec<u8>| unsafe { free_map(map.as_mut_ptr()) };
        let (mut gone, mut stays) = (map_of(&[4 * SLOT as u64]), map_of(&[12 * SLOT as u64]));
        assert!(alloc(&mut gone) && alloc(&mut stays));
        T_READ[0].store(base, Relaxed);
        T_READ[1].store(4 * SLOT, Relaxed);
        free(&mut gone);
        REFUSAL_STREAK.set((0, 0));
        let mut map = map_of(&[2 * SLOT as u64]);
        for _ in 0..20 {
            assert!(refused_under_lock(&mut map));
        }
        T_READ[1].store(0, Relaxed);
        assert!(alloc(&mut map));
        free(&mut map);
        free(&mut stays);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// What a refused retry takes under the lock and without it, alone and with other threads
    /// retrying; and how many hand-outs and releases a thread gets through beside three that retry.
    #[test]
    #[ignore = "prints timings"]
    fn benchmark_refused_retries() {
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        // (The title of statics has no lock: one stands in for it.)
        static LOCK: Mutex<()> = Mutex::new(());
        let retry = |without: bool, map: &mut Vec<u8>| {
            // SAFETY: a map of the title's shape, this thread's own.
            if without && stays_refused(title(), unsafe { estimate(map.as_mut_ptr()) }) {
                title().starve();
                RETRIES.0.fetch_add(1, Relaxed);
            } else {
                let _held = LOCK.lock().unwrap();
                let t = Locked::take();
                // SAFETY: as above.
                assert!(!unsafe { alloc_map_locked(&t, map.as_mut_ptr()) });
                t.settle();
            }
            refused();
        };
        for round in 0..5 {
            for threads in [1usize, 3] {
                for without in [false, true] {
                    let stop = AtomicBool::new(false);
                    let (tries, held) = std::thread::scope(|s| {
                        let work: Vec<_> = (0..threads)
                            .map(|_| {
                                s.spawn(|| {
                                    let mut map = map_of(&[2 * PAGE as u64, 4096, 9000]);
                                    let mut n = 0u64;
                                    while !stop.load(Relaxed) {
                                        retry(without, &mut map);
                                        n += 1;
                                    }
                                    n
                                })
                            })
                            .collect();
                        // A thread with work under the lock, 2 us each.
                        let from = Instant::now();
                        let mut held = 0u64;
                        while from.elapsed() < Duration::from_millis(200) {
                            let _held = LOCK.lock().unwrap();
                            let at = Instant::now();
                            while at.elapsed() < Duration::from_micros(2) {
                                std::hint::spin_loop();
                            }
                            held += 1;
                        }
                        stop.store(true, Relaxed);
                        (work.into_iter().map(|w| w.join().unwrap()).sum::<u64>(), held)
                    });
                    println!(
                        "round {round}, {threads} retrying, {}: {:.0} ns a retry, {held} pieces of 2 us done under the lock in 200 ms",
                        if without { "without the lock" } else { "under the lock" },
                        200e6 * threads as f64 / tries as f64,
                    );
                }
            }
        }
        REFUSAL_STREAK.set((0, 0));
    }

    /// The map's and the interface's categories keep the title's budget, on
    /// both consoles, and the world's go down with the pool; a pool too small
    /// for that lowers all of them.
    #[test]
    fn small_categories_keep_the_titles_budget() {
        let s = [1029, 96, 100, 80, 100, 16, 8, 16, 1, 0].map(|mb| mb * MIB);
        let x = [1855, 246, 200, 80, 100, 64, 8, 64, 1, 0].map(|mb| mb * MIB);
        for (title, own, asked) in [(s, 3977, 2000), (s, 3977, 1500), (x, 6236, 3000)] {
            let got = category_budgets(title, asked * MIB, own * MIB);
            assert_eq!(got[5..], title[5..]);
            for i in 0..5 {
                assert_eq!(got[i], title[i] * asked / own & !0xFFFF);
            }
            assert!(got.iter().sum::<u64>() <= asked * MIB);
        }
        let tiny = category_budgets(x, 200 * MIB, 6236 * MIB);
        assert!(tiny.iter().zip(x).all(|(&c, title)| c < title || title == 0));
    }

    /// A menu or the map lends past a full pool, up to its bound, keeps it
    /// while it is open and gives it back after; play lends nothing.
    #[test]
    fn a_menu_lends_past_a_full_pool_and_gives_it_back() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        let t = Locked::take();
        assert!(!t.lend(4 * MIB), "play");
        T_MENU.store(true, Relaxed);
        assert!(t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB);
        T_USED.store(2004 * MIB, Relaxed);
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB, "kept while it is open");
        T_USED.store(2380 * MIB, Relaxed);
        assert!(t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2384 * MIB, "no further than the bound");
        assert!(!t.lend(5 * MIB));
        T_MENU.store(false, Relaxed);
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2380 * MIB, "closed: at the use");
        T_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        assert_eq!(PAUSE_SAID.load(Relaxed), 0);
        // Never past the title's own budget, and nothing where none was lowered.
        T_MENU.store(true, Relaxed);
        OWN.store(2002 * MIB, Relaxed);
        T_USED.store(2000 * MIB, Relaxed);
        assert!(!t.lend(4 * MIB));
        LOWERED.store(0, Relaxed);
        assert!(!t.lend(1 * MIB));
        T_MENU.store(false, Relaxed);
    }

    /// Slots given back while a read still writes them are not handed out
    /// until it does not, on a page that others still use; the slots beside
    /// them are.
    #[test]
    fn slots_a_read_still_writes_are_not_handed_out_again() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _serial = title_of_statics(0, 2000 * MIB);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        let mut st = State::new(base, 2);
        let t = Locked::take();
        // A page of 1 slot that stays, 4 that go and 11 that stay.
        let _stays = st.slots(&t, 1, false).unwrap();
        let gone = st.slots(&t, 4, false).unwrap();
        let _rest = st.slots(&t, 11, false).unwrap();
        // A read writes the second and third of the four.
        T_READ[0].store(gone + SLOT, Relaxed);
        T_READ[1].store(2 * SLOT, Relaxed);
        st.unslot(&t, gone, 4, "the test");
        assert_eq!(st.slots(&t, 1, false), Some(gone));
        assert_eq!(st.slots(&t, 1, false), Some(gone + 3 * SLOT));
        let other = st.slots(&t, 2, false).unwrap();
        assert_eq!(other, base + PAGE, "a new page, not the two a read writes");
        // The read is done: the two are found again before a new page is asked for.
        T_READ[1].store(0, Relaxed);
        let fill = st.slots(&t, 14, false).unwrap();
        assert_eq!(fill, other + 2 * SLOT);
        assert_eq!(st.slots(&t, 2, false), Some(gone + SLOT));
        assert!(st.resting_small.iter().all(BTreeSet::is_empty));
        // A page whose last user goes under a read rests whole.
        T_READ[0].store(other, Relaxed);
        T_READ[1].store(SLOT, Relaxed);
        st.unslot(&t, other, 2, "the test");
        st.unslot(&t, fill, 14, "the test");
        assert!(st.resting_small.iter().all(BTreeSet::is_empty));
        assert_eq!(st.resting.len(), 1);
        T_READ[1].store(0, Relaxed);
        drop(st);
        // SAFETY: the test's reservation; nothing uses it now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A resource map of `sizes`, all virtual chunks, as the title lays one
    /// out: the counts at +0 and +1, the chunks' `{source, destination,
    /// size}` from +16.
    pub(super) fn map_of(sizes: &[u64]) -> Vec<u8> {
        map_of_kinds(sizes, &[])
    }

    /// A resource map of `virtuals` (the CPU's chunks) then `physicals`
    /// (the GPU's).
    fn map_of_kinds(virtuals: &[u64], physicals: &[u64]) -> Vec<u8> {
        let sizes: Vec<u64> = virtuals.iter().chain(physicals).copied().collect();
        let mut map = vec![0u8; 16 + 24 * sizes.len()];
        map[0] = virtuals.len() as u8;
        map[1] = physicals.len() as u8;
        for (i, size) in sizes.iter().enumerate() {
            map[16 + 24 * i + 16..16 + 24 * i + 24].copy_from_slice(&size.to_le_bytes());
        }
        map
    }

    /// In the streaming pause, a map whose estimate is lent for, of which a
    /// small chunk makes a new small page (the title's count up 64 KiB) and
    /// a later chunk finds no room in the arena, is refused with nothing
    /// handed out, and nothing lent either: the budget, the count and the
    /// loans are where they were before the map. Then the arena has room
    /// again for that later chunk alone, which is lent for and stays lent.
    #[test]
    fn a_map_refused_after_its_loan_gives_the_loan_back() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // An arena of two pages: the small page takes the first, and a block
        // of two pages then finds no room.
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 2));

        let mut map = map_of(&[4096, 2 * PAGE as u64]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 2000 * MIB, "the small page went back with the map");
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB, "the map's loan went back with it");
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty() && s.blocks.is_empty()));

        // The block alone fits the arena now: lent for, handed out, kept.
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: as above.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 2000 * MIB + 2 * PAGE as u64);
        assert_eq!(T_BUDGET.load(Relaxed), 2064 * MIB + 2 * PAGE as u64);
        assert_eq!(LOANS.load(Relaxed), 1);
        // SAFETY: as above.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(T_USED.load(Relaxed), 2000 * MIB);

        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The review's case (#2216) end to end, with pages of the CPU in the
    /// use: a budget of three pages with two of them held by a CPU chunk,
    /// and a card with room for one more page. A GPU chunk of two pages
    /// fits the budget and the room (four pages) but not the use and the
    /// room (three): refused, with nothing lent and the CPU's pages kept.
    /// In a pause with room for two pages it is lent for.
    #[test]
    fn a_loan_grows_the_pool_by_the_cards_room_past_its_use_not_its_budget() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        // Out of the pause, two pages of the CPU under the budget of three.
        let mut cpu = map_of_kinds(&[2 * page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 2 * page);

        // In the pause, room for one page: two of the GPU's are refused.
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_BUDGET.load(Relaxed), 3 * page, "nothing was lent past the use and the room");
        assert_eq!(T_USED.load(Relaxed), 2 * page, "the CPU's pages are kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        // A ceiling never rises within a pause: the next pause, with room
        // for two pages, lends for it, up to the use and the room.
        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 4 * page);
        assert_eq!(T_BUDGET.load(Relaxed), 4 * page);
        assert_eq!(LOANS.load(Relaxed), 1);

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(T_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// Over a long pause the card's room can fall as its other memory
    /// grows: a new look lowers the ceiling and a budget lent past it comes
    /// back to it, never under the use; a look with more room does not raise
    /// it again within the pause.
    #[test]
    fn the_pause_ceiling_follows_a_falling_card_room_and_never_rises() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(400 * MIB));
        let t = Locked::take();
        assert!(t.lend(100 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2400 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2164 * MIB);
        T_USED.store(2100 * MIB, Relaxed);

        // The card's other memory took the room: back to the use.
        crate::cardmem::set_room(Some(0));
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB);
        // Room again: the ceiling stays where it fell in this pause.
        crate::cardmem::set_room(Some(1000 * MIB));
        assert!(!t.lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB);

        // Over: back down with the use, to the lowered budget.
        T_PAUSE.store(0, Relaxed);
        T_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// With no figures of the card's memory, nothing is lent in the pause
    /// and nothing held: the lowered budget stands as before.
    #[test]
    fn with_no_figures_of_the_card_nothing_is_lent() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(None);
        let t = Locked::take();
        assert!(!t.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
        // Nor is the budget held under the lowered one.
        T_USED.store(1500 * MIB, Relaxed);
        t.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// The review's case on 62316b7 (#2203): a budget of three pages with
    /// one held by a CPU chunk, and room on the card for one more page. A
    /// GPU chunk of two pages fits the lowered budget (three pages), but in
    /// the pause the budget stands at the use and the room (two pages), and
    /// it is refused with nothing lent and the CPU's page kept. Once the
    /// pause is over the budget is the lowered one again, and in a pause with
    /// room for two pages the chunk goes in under the budget, with no loan.
    #[test]
    fn in_the_pause_a_hand_out_under_the_budget_is_held_to_the_cards_room() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), page);

        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_BUDGET.load(Relaxed), 2 * page, "the budget the title sees is the use and the room");
        assert_eq!(T_USED.load(Relaxed), page, "the CPU's page is kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(T_BUDGET.load(Relaxed), 3 * page, "back to the lowered budget");
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 3 * page);
        assert_eq!(T_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 0, "under the budget: no loan");

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(T_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The small pages' side of the same: in the pause with room for two
    /// more pages than the use (one, a CPU chunk's), a map of three chunks
    /// of 36 KiB passes its estimate (two pages, as if they shared them), but
    /// nine slots each do not share a page: the third needs a third new
    /// page, past the budget held at the use and the room. It is refused,
    /// nothing is lent, and the two pages already made go back with the map.
    #[test]
    fn in_the_pause_a_new_small_page_past_the_cards_room_is_refused_and_rolled_back() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 10 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 8));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));

        let mut small = map_of(&[36 << 10, 36 << 10, 36 << 10]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(small.as_mut_ptr()) });
        assert_eq!(T_BUDGET.load(Relaxed), 3 * page, "held at the use and the room");
        assert_eq!(T_USED.load(Relaxed), page, "the small pages went back with the map");
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty()));

        // SAFETY: as above.
        unsafe { free_map(cpu.as_mut_ptr()) };
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// Review on 487fafd (#2203): a new look lowers the pause's ceiling
    /// under a budget a loan raised, and before any settle a hand-out that
    /// fits under the new ceiling asks for a loan. The budget is held to the
    /// ceiling first: the hand-out fits there with no loan, and the budget
    /// the title sees is the ceiling, not the budget lent before. A hand-out
    /// past a ceiling lowered again is refused, the budget held to it all
    /// the same.
    #[test]
    fn a_loan_is_decided_with_the_budget_held_to_a_ceiling_a_new_look_lowered() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(400 * MIB));
        assert!(Locked::take().lend(100 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2164 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);

        // The card's room falls to 100 MB: a ceiling of 2100 MB, under the
        // budget of 2164 MB, and a hand-out of 64 MB fits under both.
        crate::cardmem::set_room(Some(100 * MIB));
        assert!(Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB, "held to the ceiling, not left at the budget lent");
        assert_eq!(LOANS.load(Relaxed), 1, "it fits under the ceiling: no loan");

        // Lower again, and a hand-out past it: refused, the budget held.
        crate::cardmem::set_room(Some(50 * MIB));
        assert!(!Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2050 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2050 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);
    }

    /// The same end to end: a look that takes the card's room comes between
    /// a map's settle and its loan. The loan is decided by it, and the map,
    /// which does not fit, is refused with the budget held to its ceiling,
    /// not left over it for the title's own reservations until the next
    /// hand-out or release. The same where the pause itself begins between
    /// them.
    #[test]
    fn a_look_between_a_maps_settle_and_its_loan_holds_the_budget_it_leaves() {
        let _serial = title_of_statics(1500 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // A map of 600 MB: past the budget, and refused before the arena is
        // asked, so there is none.
        let mut map = map_of(&[600 * MIB]);
        at_next_lend(|| crate::cardmem::set_room(Some(0)));
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_lend(), "the look came as the loan started");
        assert_eq!(CEILING.load(Relaxed), 1500 * MIB, "no room on the card: the use");
        assert_eq!(T_BUDGET.load(Relaxed), 1500 * MIB, "the budget the title sees is held to it");
        assert_eq!(T_USED.load(Relaxed), 1500 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);

        // The pause is over, and begins again between the settle and the
        // loan, with room on the card for 300 MB: the map is refused, and the
        // budget held to 1800 MB.
        T_PAUSE.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 * MIB));
        Locked::take().settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        at_next_lend(|| {
            T_PAUSE.store(STREAMING_PAUSE, Relaxed);
            crate::cardmem::set_room(Some(300 * MIB));
        });
        // (A first try: a retry would be refused before the lock, with no loan asked for.)
        REFUSAL_STREAK.set((0, 0));
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_lend(), "the pause began as the loan started");
        assert_eq!(CEILING.load(Relaxed), 1800 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 1800 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
    }

    /// A small generator for the walk below: xorshift64*, from a seed other
    /// than 0.
    struct Walk(u64);

    impl Walk {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        /// A chunk's size: one for slots, or one for a block of up to four
        /// pages.
        fn chunk(&mut self) -> u64 {
            let page = PAGE as u64;
            if self.below(2) == 0 { 1 + self.below(BIG - 1) } else { (1 + self.below(4)) * page - self.below(page / 2) }
        }
    }

    /// The pause and the card's room against whatever comes between (review
    /// on #2203): a walk of maps handed out and released, the title's own
    /// reservations from the pool and their release, looks at the card (with
    /// figures or none), and the pause held and let go, some of them as a
    /// loan starts, between a map's settle and its loan. After every
    /// hand-out and release:
    /// - in the pause, with figures, the budget the title sees stands at
    ///   most at the ceiling or the use, and the ceiling at most at the use
    ///   and the room of the last look (the most the pool held since that
    ///   look, any settle that read it saw no more), at most the title's own
    ///   budget; it never rises within a pause;
    /// - out of it, the budget is the lowered one, or steps back to it with
    ///   the use;
    /// - nothing is lent while the pause is not held, nor with no figures;
    /// - a budget a hand-out or a release lowers is never under the use;
    /// - the title's count is what the maps and its own reservations hold,
    ///   and a refused map leaves it, and the loans, as they were.
    #[test]
    fn the_budget_keeps_to_the_pause_and_the_cards_room_whatever_comes_between() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let up = |b: u64| b.saturating_add(0xFFFF) & !0xFFFF;
        let (start, lowered, own) = (1900 * MIB, 2000 * MIB, 3977 * MIB);
        // What the walks went through: loans, refused maps, budgets held
        // under the lowered one, budgets stepping back after a pause, and
        // looks and pauses that came as a loan started.
        let (mut lent, mut refused, mut held, mut stepping, mut between_looks, mut between_pauses) = (0, 0, 0, 0, 0, 0);
        for seed in [1u64, 2, 3, 1523, 2203, 2216, 0x5EED, 0xC0FFEE] {
            let _serial = title_of_statics(start, lowered);
            // SAFETY: a new reservation, the test's own.
            let base = unsafe { VirtualAlloc(std::ptr::null(), 64 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
            assert_ne!(base, 0, "the test's arena was reserved");
            *state() = Some(State::new(base, 64));
            let mut walk = Walk(seed);
            let mut maps: Vec<Vec<u8>> = Vec::new();
            // The title's own reservations: the use at the start is theirs.
            let mut reserved = start;
            // The room of the last look (`title_of_statics`' at first), the
            // most the pool held since it, the pause's runs (a new one at
            // each change), and the ceiling last seen in a run.
            let mut room = Some(4096 * MIB);
            let mut held_since_look = start;
            let mut run = 0u64;
            let mut last = (u64::MAX, 0u64);
            for step in 0..3000 {
                let (used0, budget0, loans0) = (T_USED.load(Relaxed), T_BUDGET.load(Relaxed), LOANS.load(Relaxed));
                let paused0 = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let room0 = room;
                // A hand-out or a release ran: the title's count is checked
                // against what is handed out, and the budget against the
                // pause. `between`: something came as one of its loans began.
                let (mut hooked, mut between) = (false, false);
                let mut ok = true;
                match walk.below(16) {
                    0..=5 => {
                        let virtuals: Vec<u64> = (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        let mut physicals: Vec<u64> = (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        if virtuals.is_empty() && physicals.is_empty() {
                            physicals.push(walk.chunk());
                        }
                        // A settle while it runs sees the use with at most
                        // a new small page for each of its small chunks.
                        let small = virtuals.iter().chain(&physicals).filter(|&&s| s < BIG).count() as u64;
                        let mut map = map_of_kinds(&virtuals, &physicals);
                        let (mut look, mut toggle) = (None, false);
                        if walk.below(3) == 0 {
                            if walk.below(2) == 0 {
                                look = Some(if walk.below(8) == 0 { None } else { Some(walk.below(700) * MIB) });
                            }
                            toggle = look.is_none() || walk.below(3) == 0;
                            at_next_lend(move || {
                                if let Some(r) = look {
                                    crate::cardmem::set_room(r);
                                }
                                if toggle {
                                    T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                                }
                            });
                            between = !unarm_lend_after(|| {
                                // SAFETY: a map of the title's shape, the test's own for the call.
                                ok = unsafe { alloc_map(map.as_mut_ptr()) };
                            });
                        } else {
                            // SAFETY: as above.
                            ok = unsafe { alloc_map(map.as_mut_ptr()) };
                        }
                        if between {
                            if let Some(r) = look {
                                room = r;
                                held_since_look = used0 + small * page;
                                between_looks += 1;
                            }
                            if toggle {
                                run += 1;
                                between_pauses += 1;
                            }
                        }
                        held_since_look = held_since_look.max(used0 + small * page);
                        if ok {
                            maps.push(map);
                        } else {
                            refused += 1;
                            let at = format!("seed {seed} step {step}: a refused map");
                            assert_eq!(T_USED.load(Relaxed), used0, "{at} gave back all it was handed");
                            assert_eq!(LOANS.load(Relaxed), loans0, "{at} gave back its loans");
                        }
                        hooked = true;
                    }
                    6..=8 => {
                        if !maps.is_empty() {
                            let mut map = maps.swap_remove(walk.below(maps.len() as u64) as usize);
                            // SAFETY: a map handed out above, once.
                            unsafe { free_map(map.as_mut_ptr()) };
                            hooked = true;
                        }
                    }
                    9 | 10 => {
                        // The title's own reservation, as `xmem_pool_reserve_q`
                        // makes it: refused past the budget.
                        let ask = (1 + walk.below(640)) * page;
                        let (u, b) = (T_USED.load(Relaxed), T_BUDGET.load(Relaxed));
                        if u + ask > b {
                            T_STARVED.store(1, Relaxed);
                        } else {
                            T_USED.store(u + ask, Relaxed);
                            reserved += ask;
                        }
                    }
                    11 => {
                        let back = walk.below(reserved.min(640 * page) / page + 1) * page;
                        T_USED.fetch_sub(back, Relaxed);
                        reserved -= back;
                    }
                    12 | 13 => {
                        room = if walk.below(8) == 0 { None } else { Some(walk.below(700) * MIB) };
                        crate::cardmem::set_room(room);
                        held_since_look = T_USED.load(Relaxed);
                    }
                    _ => {
                        T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                        if walk.below(4) == 0 {
                            // The other kind of pause, which lends nothing.
                            T_PAUSE.fetch_xor(1, Relaxed);
                        }
                        run += 1;
                    }
                }
                held_since_look = held_since_look.max(T_USED.load(Relaxed));
                if !hooked {
                    continue;
                }
                let (used, budget, ceiling, loans) =
                    (T_USED.load(Relaxed), T_BUDGET.load(Relaxed), CEILING.load(Relaxed), LOANS.load(Relaxed));
                let paused = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let at = format!("seed {seed} step {step}: used {used:#x} budget {budget:#x} ceiling {ceiling:#x}");
                let counted = state().as_ref().map_or(0, |s| s.counted);
                assert_eq!(used, reserved + counted, "{at}: the title's count is what is held");
                assert!(budget <= own.max(up(used)), "{at}: past the title's own budget");
                if budget < budget0 {
                    assert!(budget >= up(used.min(used0)), "{at}: lowered under the use");
                }
                if loans > loans0 {
                    lent += 1;
                }
                if !between && !(paused0 && paused) {
                    assert_eq!(loans, loans0, "{at}: lent out of the pause");
                }
                if !between && room0.is_none() {
                    assert_eq!(loans, loans0, "{at}: lent with no figures");
                }
                if paused {
                    let Some(r) = room else { continue };
                    assert!(budget <= (ceiling & !0xFFFF).max(up(used)), "{at}: the budget over the ceiling");
                    let most = (own.min(held_since_look + r) & !0xFFFF).max(held_since_look);
                    assert!(ceiling != 0 && ceiling <= most, "{at}: the ceiling past the use and the room ({most:#x})");
                    if last.0 == run {
                        assert!(ceiling <= last.1, "{at}: the ceiling rose within a pause");
                    }
                    last = (run, ceiling);
                    held += u64::from(budget < lowered);
                } else {
                    assert_eq!(ceiling, 0, "{at}: a ceiling out of the pause");
                    assert!(budget == lowered || (budget > lowered && budget <= up(used)), "{at}: out of the pause");
                    stepping += u64::from(budget > lowered);
                }
            }
            for mut map in maps {
                // SAFETY: the maps handed out above, each once.
                unsafe { free_map(map.as_mut_ptr()) };
            }
            assert_eq!(T_USED.load(Relaxed), reserved, "seed {seed}: all the maps gave back what they held");
            assert!(state().as_ref().is_some_and(|s| s.counted == 0 && s.blocks.is_empty() && s.small.is_empty()));
            *state() = None;
            // SAFETY: the test's reservation; nothing in it is handed out now.
            unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        }
        // The walks went through what they are for.
        for (n, what) in [
            (lent, "loans"),
            (refused, "refused maps"),
            (held, "budgets held under the lowered one"),
            (stepping, "budgets stepping back"),
            (between_looks, "looks between a settle and a loan"),
            (between_pauses, "pauses changed between a settle and a loan"),
        ] {
            assert!(n > 0, "no {what} in the walks");
        }
    }

    /// Runs `f`, then takes back what no loan in it ran ([`at_next_lend`]);
    /// whether there was any.
    fn unarm_lend_after(f: impl FnOnce()) -> bool {
        f();
        unarm_lend()
    }
}
