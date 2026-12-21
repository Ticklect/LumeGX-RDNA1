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
//! counter stands at the budget. The peak is kept. This module keeps its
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
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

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

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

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
///   waited for seconds). Larger cards keep it too: nothing measured says more.
/// - 5 to 7 GiB (6 GB cards): 2000, the script's own fallback "if VRAM runs
///   out" and the budget the docs give 6 GB cards; a third of the card's
///   memory, which other builds take on cards under 10 GiB, comes to the same.
/// - under 5 GiB (4 GB cards): 1500, the budget the docs give a 4 GB card.
/// - not known (0): 3000, as before.
pub fn auto_budget_mb(dedicated_mb: u64) -> (u64, &'static str) {
    match dedicated_mb {
        0 => (3000, "the card's memory is not known: the budget of an 8 GB card"),
        mb if mb >= 7 * 1024 => (3000, "a card of 8 GB or more"),
        mb if mb >= 5 * 1024 => (2000, "a card of 6 GB"),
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
    let (mb, why) = auto_budget_mb(dedicated_mb);
    tracing::info!(
        dedicated_mb,
        budget_mb = mb,
        "streamed memory: budget auto (--stream-budget auto): {why}"
    );
    mb << 20
}

/// The budget the launch asked for (`larp run --stream-budget`) takes
/// the place of the title's, with the category budgets lowered in its
/// ratio.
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
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for (--stream-budget) is not below the title's, which stays"
        );
        return;
    }
    let mut categories = [[0u64; 2]; CATEGORIES];
    for (i, c) in categories.iter_mut().enumerate() {
        let at = (t.categories + i * 8) as *mut u64;
        // SAFETY: the title's ten budgets, eight bytes each, in its mapped
        // image; its init thread is in the pager's init and nothing reads
        // them before a hand-out.
        unsafe {
            c[0] = at.read_volatile();
            c[1] = ((u128::from(c[0]) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF;
            at.write_volatile(c[1]);
        }
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    OWN.store(own, Relaxed);
    LOWERED.store(asked, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB (--stream-budget), its category budgets from {} MB to {} MB",
        own >> 20,
        asked >> 20,
        mb(0),
        mb(1)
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
    lower_budget();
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
        #[cfg(test)]
        TITLE_LOCKS.set(TITLE_LOCKS.get() + 1);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
        #[cfg(test)]
        TITLE_LOCKS.set(TITLE_LOCKS.get() - 1);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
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
        self.0.pause != 0 && unsafe { (self.0.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0
    }

    /// A hand-out of `asked` bytes does not fit under the budget as the
    /// hand-out's settle left it. The budget is settled again first
    /// ([`Locked::settle`]): a look at the card or a change of the pause
    /// since then is taken before anything is decided, and a loan is decided
    /// against the very ceiling that settle held the budget to, never with
    /// the budget over it (review on #2203). Then true where the hand-out fits
    /// under the budget so settled; in the title's streaming pause, true
    /// where the budget is raised to fit it ([`loan`]); false (the hand-out
    /// is refused) outside the pause, where no budget was lowered, with no
    /// figures of the card, or where it would not fit under the pause's
    /// ceiling ([`Locked::pause_ceiling`]). The first loan of a pause is
    /// said, and a pause with no figures to lend by.
    fn lend(&self, asked: u64) -> bool {
        #[cfg(test)]
        tests::at_lend();
        let pause = self.settle();
        let Some(need) = self.used().checked_add(asked) else {
            return false;
        };
        if need <= self.budget() {
            return true;
        }
        let mb = |b: u64| b >> 20;
        let (ceiling, room) = match pause {
            Pause::Off => return false,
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
            if PAUSE_SAID.swap(0, Relaxed) != 0 {
                tracing::info!(
                    loans = LOANS.load(Relaxed),
                    "streamed memory: the title's streaming pause is over with the budget at {} MB (in use {} MB); \
                     it goes back to {} MB{}",
                    mb(budget),
                    mb(self.used()),
                    mb(lowered),
                    if budget > lowered { " as the use falls" } else { "" }
                );
            }
            let to = if budget < lowered { lowered } else { repaid(budget, lowered, self.used()) };
            if to != budget {
                self.set_budget(to);
                if budget > lowered && to == lowered {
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

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(self.address(page), PAGE << order);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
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
            if self.written(page, order) {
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
        // SAFETY: inside the arena's reservation, which is ours.
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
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
        let run = if s.used == u16::MAX { 0 } else { longest_free(s.used).1 } as usize;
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

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots(&mut self, t: &Locked, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let found = (n as usize..=16)
                .filter_map(|run| self.runs[usize::from(gpu)][run].first().copied())
                .min();
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.used, n).expect("a page indexed by its longest free run has it");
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
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16 });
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
                    self.set_small(page, Small { gpu, used: u16::MAX });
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
            self.set_small(page, s);
            return;
        }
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
        let given_back = GIVEN_BACK.load(SeqCst);
        if past_refusal_burst(given_back) {
            // Out of the title's lock: the threads that give memory back get it and the core.
            if REFUSAL_STREAK.get().1 > REFUSAL_WAIT_FROM && refusal_wait_on() {
                wait_for_release(given_back, REFUSAL_WAIT);
            } else {
                std::thread::yield_now();
            }
        }
    }
    done
}

/// Releases of maps so far ([`free_map`]): a refused thread's streak starts
/// again after one, as something may fit now ([`past_refusal_burst`]), and a
/// thread that waits for a release ([`wait_for_release`]) waits for it to move.
static GIVEN_BACK: AtomicU64 = AtomicU64::new(0);

/// Refusals in a row past which a thread, with `LARP_STREAM_REFUSAL_WAIT=1`,
/// waits for a release (at most [`REFUSAL_WAIT`]) after each instead of
/// yielding ([`alloc_map`]): 16 retried at full speed, then 48 yields, then
/// waits. A yield gives the core only to a thread that is ready; with the pool
/// full for longer, the thread still takes the title's lock again at once.
const REFUSAL_WAIT_FROM: u32 = 64;

/// The longest wait for a release ([`wait_for_release`]): a wake that does not
/// come costs at most this.
const REFUSAL_WAIT: std::time::Duration = std::time::Duration::from_millis(1);

/// `LARP_STREAM_REFUSAL_WAIT`: 1 on; off when not set. Said once.
fn refusal_wait_on() -> bool {
    // 0: not read yet; 1: off; 2: on.
    match REFUSAL_WAIT_SWITCH.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var("LARP_STREAM_REFUSAL_WAIT").is_ok_and(|v| v.trim() == "1");
            if REFUSAL_WAIT_SWITCH.swap(if on { 2 } else { 1 }, Relaxed) == 0 && on {
                tracing::info!(
                    "streamed memory: a thread refused more than {REFUSAL_WAIT_FROM} times in a row waits for a release, \
                     at most {} ms, after each (LARP_STREAM_REFUSAL_WAIT)",
                    REFUSAL_WAIT.as_millis()
                );
            }
            on
        }
    }
}
static REFUSAL_WAIT_SWITCH: AtomicU8 = AtomicU8::new(0);

/// Threads in [`wait_for_release`], so that a release with none skips the lock.
static WAITING: AtomicUsize = AtomicUsize::new(0);
/// What [`wait_for_release`] waits on and [`wake_refused`] signals. Not the
/// title's lock: no thread holds that while it waits.
static RELEASED: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

#[cfg(test)]
thread_local! {
    /// The title's locks this thread holds ([`Locked`]), for the tests.
    static TITLE_LOCKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Waits begun ([`wait_for_release`]), for the tests.
#[cfg(test)]
static WAITS: AtomicU64 = AtomicU64::new(0);

/// Waits until a map is released after the refused thread read [`GIVEN_BACK`]
/// as `seen`, or `bound` has passed; true if a release came. Never under the
/// title's lock. No release is lost: the thread counts itself in [`WAITING`]
/// before it looks at [`GIVEN_BACK`] again under [`RELEASED`]'s lock, and a
/// release moves [`GIVEN_BACK`] before it looks at [`WAITING`] (both in one
/// order for all threads), so either the waiter sees the release or the release
/// sees the waiter, takes the lock and wakes it.
fn wait_for_release(seen: u64, bound: std::time::Duration) -> bool {
    #[cfg(test)]
    assert_eq!(TITLE_LOCKS.get(), 0, "a refused thread waits for a release under the title's lock");
    #[cfg(test)]
    WAITS.fetch_add(1, Relaxed);
    WAITING.fetch_add(1, SeqCst);
    let held = RELEASED.0.lock().unwrap_or_else(|e| e.into_inner());
    let (held, waited) = RELEASED
        .1
        .wait_timeout_while(held, bound, |_| GIVEN_BACK.load(SeqCst) == seen)
        .unwrap_or_else(|e| e.into_inner());
    drop(held);
    WAITING.fetch_sub(1, SeqCst);
    !waited.timed_out()
}

/// After a release ([`free_map`], out of the title's lock): wakes the threads
/// that wait for one ([`wait_for_release`]); with none, one load.
fn wake_refused() {
    if WAITING.load(SeqCst) != 0 {
        let _held = RELEASED.0.lock().unwrap_or_else(|e| e.into_inner());
        RELEASED.1.notify_all();
    }
}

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
/// a tight loop, each try taking the title's pager lock and a core from the threads
/// that would give memory back. A yield returns at once when nothing else is
/// ready and never sleeps out a timer tick, so the frame thread is not held
/// (ka1qux/clancy-larp 920c68e; the same bound in vodka, Larp-Navi and larp).
fn past_refusal_burst(given_back: u64) -> bool {
    let (seen, streak) = REFUSAL_STREAK.get();
    let streak = if streak == 0 || seen != given_back { 1 } else { streak.saturating_add(1) };
    REFUSAL_STREAK.set((given_back, streak));
    streak > REFUSAL_BURST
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
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    t.settle();
    // As the budget stands before any loan of this map's (for the map, or
    // for a new small page of it): a map refused after them takes them back.
    let before = t.loans();
    if t.used().wrapping_add(total) > t.budget() && !t.lend(total) {
        t.starve();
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
    GIVEN_BACK.fetch_add(1, SeqCst);
    drop(g);
    drop(t);
    // And those that wait for a release are woken, out of the title's lock.
    wake_refused();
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
const COUNTS: usize = 27;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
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
         under a read {:.2} (resting now {}); now in use {:.1} MB by its count, {:.1} MB by the title's \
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
        let mb = |dedicated| auto_budget_mb(dedicated).0;
        // The RX 5700 XT's 8150 MB, and other 8 GB cards: today's 3000.
        assert_eq!(mb(8150), 3000);
        assert_eq!(mb(8192), 3000);
        assert_eq!(mb(7 * 1024), 3000);
        // Larger cards keep it (the R9700's 32573 MB).
        assert_eq!([12 * 1024, 16 * 1024, 32573].map(mb), [3000; 3]);
        // 6 GB cards.
        assert_eq!([7 * 1024 - 1, 6144, 6128, 5 * 1024].map(mb), [2000; 4]);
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

    const MIB: u64 = 1 << 20;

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
    static T_PAUSE: AtomicU8 = AtomicU8::new(0);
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
    fn title_of_statics(used: u64, lowered: u64) -> std::sync::MutexGuard<'static, ()> {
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
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(lowered, Relaxed);
        CEILING.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        unarm_lend();
        crate::cardmem::set_room(Some(4096 * MIB));
        serial
    }

    /// A release as [`free_map`] ends one: [`GIVEN_BACK`] moves, the waiters are woken.
    fn release() {
        GIVEN_BACK.fetch_add(1, SeqCst);
        wake_refused();
    }

    #[test]
    fn a_refused_thread_is_woken_by_a_release_before_its_bound() {
        let _serial = title_of_statics(0, 0);
        let seen = GIVEN_BACK.load(SeqCst);
        let releaser = std::thread::spawn(|| {
            // Until the waiter waits.
            while WAITING.load(SeqCst) == 0 {
                std::thread::yield_now();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            release();
        });
        let started = std::time::Instant::now();
        assert!(wait_for_release(seen, std::time::Duration::from_secs(10)), "woken by the release");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        releaser.join().unwrap();
        assert_eq!(WAITING.load(SeqCst), 0);
    }

    #[test]
    fn a_refused_thread_waits_out_its_bound_without_a_release() {
        let _serial = title_of_statics(0, 0);
        let seen = GIVEN_BACK.load(SeqCst);
        let started = std::time::Instant::now();
        assert!(!wait_for_release(seen, std::time::Duration::from_millis(20)));
        assert!(started.elapsed() >= std::time::Duration::from_millis(20));
        assert_eq!(WAITING.load(SeqCst), 0);
        // A wake with nobody waiting takes no lock and changes nothing.
        wake_refused();
        assert_eq!(GIVEN_BACK.load(SeqCst), seen);
    }

    /// The refused thread reads [`GIVEN_BACK`] after its hand-out, out of the
    /// lock, and waits later: a release in between ends the wait at once,
    /// wherever it falls.
    #[test]
    fn a_release_between_the_check_and_the_wait_is_not_lost() {
        let _serial = title_of_statics(0, 0);
        // Before the wait starts.
        let seen = GIVEN_BACK.load(SeqCst);
        release();
        let started = std::time::Instant::now();
        assert!(wait_for_release(seen, std::time::Duration::from_secs(10)));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // Anywhere around the wait's start: each wait ends long before its bound.
        let go = std::sync::Arc::new(std::sync::Barrier::new(2));
        let releaser = {
            let go = go.clone();
            std::thread::spawn(move || {
                for _ in 0..2000 {
                    go.wait();
                    release();
                    go.wait();
                }
            })
        };
        for round in 0..2000 {
            let seen = GIVEN_BACK.load(SeqCst);
            go.wait();
            let started = std::time::Instant::now();
            assert!(wait_for_release(seen, std::time::Duration::from_secs(10)), "round {round}: woken");
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "round {round}: woken late");
            go.wait();
        }
        releaser.join().unwrap();
        assert_eq!(WAITING.load(SeqCst), 0);
    }

    #[test]
    #[should_panic(expected = "under the title's lock")]
    fn a_wait_under_the_title_lock_is_caught() {
        let _serial = title_of_statics(0, 0);
        let _t = Locked::take();
        wait_for_release(GIVEN_BACK.load(SeqCst), std::time::Duration::from_millis(1));
    }

    /// With the switch on, a thread refused for the budget over and over: no
    /// wait in its first 64 refusals, a wait after each from then on, every one
    /// out of the title's lock (the check in [`wait_for_release`]), and a
    /// release starts the streak again.
    #[test]
    fn refused_hand_outs_wait_only_past_the_burst_and_never_under_the_lock() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        REFUSAL_WAIT_SWITCH.store(2, Relaxed);
        REFUSAL_STREAK.set((0, 0));
        let mut map = map_of(&[2 * PAGE as u64]);
        let mut refuse = || {
            let started = std::time::Instant::now();
            // SAFETY: a map of the title's shape, the test's own for the call.
            assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
            started.elapsed()
        };
        let waits = WAITS.load(Relaxed);
        for _ in 0..REFUSAL_WAIT_FROM {
            refuse();
        }
        assert_eq!(WAITS.load(Relaxed), waits, "no waits in the first {REFUSAL_WAIT_FROM}");
        for _ in 0..3 {
            assert!(refuse() >= REFUSAL_WAIT, "a wait of its bound past them");
        }
        assert_eq!(WAITS.load(Relaxed), waits + 3);
        assert_eq!(TITLE_LOCKS.get(), 0);
        // A release: the next refusal is the first of a new streak, with no wait.
        release();
        refuse();
        assert_eq!(REFUSAL_STREAK.get().1, 1);
        assert_eq!(WAITS.load(Relaxed), waits + 3);
        // Switch off: past the burst a yield, no wait.
        REFUSAL_WAIT_SWITCH.store(1, Relaxed);
        for _ in 0..REFUSAL_WAIT_FROM + 3 {
            refuse();
        }
        assert_eq!(WAITS.load(Relaxed), waits + 3);
        REFUSAL_WAIT_SWITCH.store(0, Relaxed);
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

    /// A resource map of `sizes`, all virtual chunks, as the title lays one
    /// out: the counts at +0 and +1, the chunks' `{source, destination,
    /// size}` from +16.
    fn map_of(sizes: &[u64]) -> Vec<u8> {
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
