//! The host GPU: one D3D12 device, two queues (`crate::queues`: the title's
//! graphics queue and the layer's own work on one, the title's compute
//! queues on the other), and a window to present on.
//!
//! Submissions are sent ahead and land on a thread of their own ([`late`]);
//! in the timing run every submission is waited for, so CPU and GPU never
//! overlap there.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

use crate::askwhy::{Ask, Who};
use crate::hostmem::Pool;

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// The render target slots of a thread's own view heap ([`Host::rtv`]):
/// as many as a list binds at once.
const TARGET_SLOTS: u32 = D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT;

/// A thread's own host target views ([`Host::rtv`], [`Host::dsv`]):
/// [`TARGET_SLOTS`] render target slots and one depth slot, in heaps made
/// at the thread's first view. A view lives only until the command that
/// names it is recorded (`OMSetRenderTargets` or a `Clear*View`: D3D12
/// copies the descriptors at that call), and only the thread that owns a
/// slot writes it, so no other thread's view can take its place between
/// the making and the recording. Every caller records before it makes
/// another view at the same slot: the targets of a draw take one slot each,
/// by their place; a clear and a layer pass make one view and record it at
/// once. The heaps are released when the thread ends; the host device,
/// static, outlives them.
struct TargetViews {
    rtvs: ID3D12DescriptorHeap,
    dsvs: ID3D12DescriptorHeap,
}

thread_local! {
    static TARGET_VIEWS: std::cell::OnceCell<TargetViews> = const { std::cell::OnceCell::new() };
}

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    /// The host queues, by `crate::queues::GRAPHICS` and `COMPUTE`.
    queues: [ID3D12CommandQueue; 2],
    /// Each queue's fence, signalled behind what goes to it.
    fences: [ID3D12Fence; 2],
    /// The last value signalled on each queue's fence, behind the
    /// submission lock.
    submitted: Mutex<[u64; 2]>,
    /// The same values once their signals are on the queues, for threads
    /// that do not hold the submission lock (the relay's fetch).
    signalled: [std::sync::atomic::AtomicU64; 2],
    /// Per queue, the value of the other queue's fence it was told to wait
    /// for last ([`Host::order`]); held while a wait is put on a queue, so
    /// that what any thread sends after it is behind it.
    waited: Mutex<[u64; 2]>,
    /// Per host queue, the other queue's fence value the title's waits put
    /// its work behind, the highest so far ([`Host::title_ordered`]).
    ordered: [std::sync::atomic::AtomicU64; 2],
    /// A send of the layer's went to the graphics queue in the submission
    /// being prepared ([`Host::graphics_send`], [`Host::sends_signal`]).
    sends_made: std::sync::atomic::AtomicBool,
    /// The graphics queue's fence value signalled behind the layer's last
    /// sends ([`Host::sends_signal`]).
    sends_at: std::sync::atomic::AtomicU64,
    /// The copy queue: copies from upload memory into buffers in the
    /// card's memory, run beside the host queues ([`Host::copy_send`]); its
    /// fence, signalled behind each send.
    copy_queue: ID3D12CommandQueue,
    copy_fence: ID3D12Fence,
    /// The last value signalled on `copy_fence` (sent under the submission
    /// lock).
    copy_sent: std::sync::atomic::AtomicU64,
    /// Per host queue, the value of `copy_fence` it was told to wait for
    /// last, or found reached ([`Host::behind_copies`]).
    copy_waited: Mutex<[u64; 2]>,
    /// Signalled on the graphics queue behind each send that maps chunks
    /// of the pieces' buffers ([`Host::geometry_tiles_sent`]): the last
    /// value signalled, and the value the copy queue was told to wait for
    /// last ([`Host::copies_behind_tiles`]). Both under the submission lock.
    tiles_fence: ID3D12Fence,
    tiles_sent: std::sync::atomic::AtomicU64,
    tiles_waited: std::sync::atomic::AtomicU64,
    /// Waited on under the submission lock, for `fences[GRAPHICS]`.
    event: HANDLE,
    /// The size of a render target descriptor, for the slots of the
    /// threads' own view heaps ([`TargetViews`]; the depth heap has one).
    rtv_size: u32,
    /// With `LARP_D3D12_DEBUG` set: the debug layer's messages.
    messages: Option<ID3D12InfoQueue>,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
    /// What the host can do, asked once when the device was made.
    pub(crate) caps: crate::caps::Caps,
    /// The host-dependent features chosen from `caps` and their switches.
    pub(crate) features: crate::caps::Features,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
static RETIRED: Mutex<Waiting<(u64, Retired)>> = Mutex::new(Waiting::new());
/// Submissions started and finished (waited for).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Host submissions started so far, and the number up to which they have
/// finished: what is noted at the first is read by no list the card may
/// still run once the second has reached it.
pub(crate) fn submissions() -> (u64, u64) {
    (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire))
}

/// A list of ours sent ahead of a submission, open, and the lease of the
/// allocator it records from (`crate::allocators`).
type Small = (crate::allocators::Lease, ID3D12GraphicsCommandList);

/// The graphics queue's lists of the layer's sends ([`Host::small_list`]:
/// readback objects' bytes up to their copies, [`Host::small_send`]; the
/// texture events' uploads; title lists' waits
/// recorded anew), each with the submission it went in, the lease of the
/// allocator it was recorded from and the copies it names, held until that
/// submission has finished ([`FINISHED`]); then the lease goes back and the
/// list is used again.
type SmallList = (
    u64,
    Option<crate::allocators::Lease>,
    ID3D12GraphicsCommandList,
    Vec<std::sync::Arc<crate::shadow::Shadow>>,
);
static SMALL_LISTS: Mutex<Vec<SmallList>> = Mutex::new(Vec::new());

thread_local! {
    /// The list of the sends ahead of the submission this thread prepares,
    /// with the copies it names ([`Host::ahead_list`]).
    static AHEAD: std::cell::RefCell<Option<(Small, Vec<std::sync::Arc<crate::shadow::Shadow>>)>> =
        const { std::cell::RefCell::new(None) };
    /// The loaded handles whose uploads went into that list
    /// (`LARP_SUBMIT_MIPS_AHEAD`, `Host::mips_send`): told sent
    /// (`crate::mips::sent`) once the list is on the queue.
    static MIPS_SENT_AHEAD: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The handles of [`MIPS_SENT_AHEAD`], told sent: the list of the sends
/// ahead that holds their uploads is on the queue.
fn mips_sent_ahead() {
    let handles = MIPS_SENT_AHEAD.with(|m| std::mem::take(&mut *m.borrow_mut()));
    for handle in handles {
        crate::mips::sent(handle);
    }
}

#[cfg(test)]
mod mips_ahead_tests {
    /// The handles noted while the sends ahead are recorded are told sent
    /// once, when the list goes, and not again by the next send.
    #[test]
    fn handles_noted_for_the_sends_ahead_are_told_once_when_they_go() {
        super::MIPS_SENT_AHEAD.with(|m| m.borrow_mut().extend([0x1000_0000_u64, 0x1000_0040]));
        super::mips_sent_ahead();
        assert!(super::MIPS_SENT_AHEAD.with(|m| m.borrow().is_empty()));
        super::mips_sent_ahead();
        assert!(super::MIPS_SENT_AHEAD.with(|m| m.borrow().is_empty()));
    }
}

/// The copy queue's lists ([`Host::copy_send`]), each with the submission
/// it went ahead of and the lease of the allocator it was recorded from:
/// given back, and the list used again, once that submission has finished
/// ([`FINISHED`]), which its queue ran behind the list's copies.
type CopyList = (u64, Option<crate::allocators::Lease>, ID3D12GraphicsCommandList);
static COPY_LISTS: Mutex<Vec<CopyList>> = Mutex::new(Vec::new());

/// Keeps `small`, closed and sent ahead of submission `number`, with the
/// copies it names ([`SMALL_LISTS`]).
fn keep_small(number: u64, (lease, list): Small, held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
    lease.closed();
    SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list, held));
}

/// Keeps `copy`, closed and sent ahead of submission `number` on the copy
/// queue ([`COPY_LISTS`]).
fn keep_copy(number: u64, (lease, list): Small) {
    lease.closed();
    COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list));
}

/// How the fed heap's last send went with `LARP_FEED_SCATTER` on
/// ([`Host::heap_scatter`]): none yet, as copies on the copy queue, as a
/// scatter on the graphics queue.
static FEED_SENT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
const FEED_BY_COPY_QUEUE: u8 = 1;
const FEED_BY_SCATTER: u8 = 2;

/// Copies were sent to the copy queue ([`Host::copy_send`]) that its fence
/// is not yet signalled behind: signalled where the next host submission's
/// queue goes behind them ([`Host::behind_copies`]).
static COPIES_UNSIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Since the last frame line: host submissions whose queue was to go behind
/// copies of the copy queue it was not behind yet ([`Host::behind_copies`]),
/// and of them those for which the copy queue had not reached them (a wait
/// was put on the queue).
static COPY_WAITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Since the last frame line: per [`CopyClass`], the copies the copy queue
/// was sent and their bytes; then its lists (each an `ExecuteCommandLists`
/// call of its own) and its fence signals.
static COPY_COUNTS: [std::sync::atomic::AtomicU64; 2 * COPY_CLASSES + 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2 * COPY_CLASSES + 2];
const COPY_LIST_COUNT: usize = 2 * COPY_CLASSES;
const COPY_SIGNAL_COUNT: usize = 2 * COPY_CLASSES + 1;

/// What a copy on the copy queue carries (for the counts only).
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum CopyClass {
    /// The fed graphics heap (`crate::heapfeed`).
    Heap = 0,
    /// A buffer object's bytes (`crate::bufobj`, `crate::shadow::owned_sends`).
    Object = 1,
    /// A taken buffer's bytes (`crate::wcheap`, `crate::shadow::owned_sends`).
    Taken = 2,
    /// Pieces' bytes (`crate::pieces`, [`Host::pieces_send`]).
    Pieces = 3,
}

/// How many [`CopyClass`]es there are.
const COPY_CLASSES: usize = 4;

/// A copy the copy queue makes ([`Host::copy_send`]): `len` bytes from
/// `offset` of upload buffer `from` to offset `at` of buffer `to` in the
/// card's memory.
pub(crate) struct CopyUp {
    pub(crate) class: CopyClass,
    pub(crate) to: ID3D12Resource,
    pub(crate) from: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// Disjoint ranges `[from, to)` of one buffer by their start, those that
/// touch joined.
/// Borrowed equivalent of [`CopyUp`] so callers can submit without cloning
/// `ID3D12Resource` COM pointers per copy.
pub(crate) struct CopyRef<'a> {
    pub(crate) class: CopyClass,
    pub(crate) to: &'a ID3D12Resource,
    pub(crate) from: &'a ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

#[derive(Default)]
struct Spans(std::collections::BTreeMap<u64, u64>);

impl Spans {
    /// Whether one range holds all of `[from, to)`.
    fn covers(&self, from: u64, to: u64) -> bool {
        self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
    }

    /// Whether a range shares a byte with `[from, to)`.
    fn meets(&self, from: u64, to: u64) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
    }

    fn add(&mut self, mut from: u64, mut to: u64, scratch: &mut Vec<u64>) {
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            from = a;
            to = to.max(b);
        }
        scratch.clear();
        scratch.extend(self.0.range(from..=to).map(|(&a, _)| a));
        for &a in scratch.iter() {
            if let Some(b) = self.0.remove(&a) {
                to = to.max(b);
            }
        }
        self.0.insert(from, to);
    }
}

/// The copies `copies` in the order they were taken, as the copy
/// queue's runs: indices into `copies`, with independent writes optionally
/// reordered within each run for batching. The same bytes are the
/// same offsets of the same buffer (the destinations are buffers of their
/// own: no two alias). A copy all of whose bytes later copies write is left
/// out (those hold later bytes); a copy that writes a byte an earlier copy
/// of the run writes begins the next run, which the queue runs after it.
fn copy_runs(copies: &[CopyRef<'_>], batch: bool) -> Vec<Vec<usize>> {
    let (mut runs, ordered) = plan_copy_runs(copies.len(), batch, |i| {
        let c = &copies[i];
        (c.to.as_raw() as usize, c.at, c.len)
    });
    if batch && !ordered {
        for run in &mut runs {
            if run.len() > 2 {
                run.sort_unstable_by_key(|&i| {
                    let c = &copies[i];
                    (c.to.as_raw() as usize, c.from.as_raw() as usize, c.at)
                });
            }
        }
    }
    runs
}

/// One run of [`copy_runs`] recorded into `list`, its copies counted by class
/// in `local`: with `opt` (`LARP_OPT_COPY_BATCH`) sorted by buffers and
/// offset, and copies that continue one another from and into the same
/// buffers joined into one.
///
/// # Safety
/// `list` is open; every buffer of `copies` is alive until the list has run.
unsafe fn emit_copy_run(
    list: &ID3D12GraphicsCommandList,
    copies: &[CopyRef<'_>],
    run: &[usize],
    local: &mut [u64; 2 * COPY_CLASSES],
    opt: bool,
) {
    // SAFETY: as the caller promises.
    unsafe {
        if opt {
            let mut i = 0;
            while i < run.len() {
                let first = &copies[run[i]];
                let mut len = first.len;
                let to_raw = first.to.as_raw();
                let from_raw = first.from.as_raw();
                while i + 1 < run.len() {
                    let next = &copies[run[i + 1]];
                    if next.class as usize == first.class as usize
                        && next.to.as_raw() == to_raw
                        && next.from.as_raw() == from_raw
                        && first.at + len == next.at
                        && first.offset + len == next.offset
                    {
                        len += next.len;
                        i += 1;
                    } else {
                        break;
                    }
                }
                list.CopyBufferRegion(first.to, first.at, first.from, first.offset, len);
                local[2 * first.class as usize] += 1;
                local[2 * first.class as usize + 1] += len;
                i += 1;
            }
        } else {
            for &idx in run.iter() {
                let copy = &copies[idx];
                list.CopyBufferRegion(copy.to, copy.at, copy.from, copy.offset, copy.len);
                local[2 * copy.class as usize] += 1;
                local[2 * copy.class as usize + 1] += copy.len;
            }
        }
    }
}

/// The copies one send recorded (`local`, by class as [`emit_copy_run`]
/// counts them) in `runs` runs, to the submission work's counts
/// (`crate::submitwork`).
fn copy_work(local: &[u64; 2 * COPY_CLASSES], runs: usize) {
    let (calls, bytes) = local.chunks_exact(2).fold((0, 0), |(c, b), pair| (c + pair[0], b + pair[1]));
    crate::submitwork::add(crate::submitwork::COPY_CALLS, calls);
    crate::submitwork::add(crate::submitwork::COPY_BYTES, bytes);
    crate::submitwork::add(crate::submitwork::COPY_RUNS, runs as u64);
}

#[derive(Default)]
struct GenSpans {
    gen_id: u32,
    spans: Spans,
}

/// The flag says that the destination sort already put the batch in emission order.
pub(crate) fn plan_copy_runs(n: usize, batch: bool, get: impl Fn(usize) -> (usize, u64, u64)) -> (Vec<Vec<usize>>, bool) {
    if n == 0 {
        return (Vec::new(), false);
    }
    if n == 1 {
        return (vec![vec![0]], false);
    }
    thread_local! {
        static COPY_RUNS_SCRATCH: std::cell::RefCell<(
            Vec<(usize, u64, u64, u32)>,
            Vec<u8>,
            Spans,
            FastMap<usize, GenSpans>,
            Vec<u64>,
            u32,
        )> = std::cell::RefCell::new((
            Vec::new(),
            Vec::new(),
            Spans::default(),
            FastMap::default(),
            Vec::new(),
            0,
        ));
    }
    COPY_RUNS_SCRATCH.with(|cell| {
        let (items, state, cluster_spans, run_map, scratch, gen_ctr) = &mut *cell.borrow_mut();
        items.clear();
        items.reserve(n);
        let mut any_zero = false;
        for i in 0..n {
            let (to, at, len) = get(i);
            if len == 0 {
                any_zero = true;
            }
            items.push((to, at, at.saturating_add(len), i as u32));
        }
        // Sort by (buffer, start offset) so overlapping intervals on the same
        // buffer are contiguous connected components.
        items.sort_unstable_by_key(|&(to, at, _, _)| (to, at));

        // Within disjoint nonempty destinations no third write can separate two
        // contiguous destinations. This order therefore exposes every possible
        // merge to emit_copy_run, which still checks source, offset and class.
        // Keep the original order for small runs and when batching is disabled.
        if batch && n > 2 && !any_zero
            && items.windows(2).all(|w| w[0].0 != w[1].0 || w[0].2 <= w[1].1)
        {
            return (vec![items.iter().map(|item| item.3 as usize).collect()], true);
        }

        // 0 = dropped (covered by later copies), 1 = kept & disjoint, 2 = kept & clustered.
        state.clear();
        state.resize(n, 1);
        let mut any_clustered = false;
        let mut kept_count = n;

        let mut start = 0usize;
        while start < n {
            let to = items[start].0;
            let mut max_end = items[start].2;
            let mut end = start + 1;
            while end < n && items[end].0 == to {
                let cur_at = items[end].1;
                if cur_at < max_end || (any_zero && cur_at <= max_end) {
                    if items[end].2 > max_end {
                        max_end = items[end].2;
                    }
                    end += 1;
                } else {
                    break;
                }
            }
            let clen = end - start;
            if clen == 1 {
                // Singleton: cannot be covered by or conflict with any other copy.
            } else if clen == 2 && !any_zero {
                let mut a = items[start];
                let mut b = items[start + 1];
                if a.3 > b.3 {
                    std::mem::swap(&mut a, &mut b);
                }
                // `a` is earlier than `b`.
                if b.1 <= a.1 && b.2 >= a.2 {
                    state[a.3 as usize] = 0;
                    kept_count -= 1;
                    // `b` is now alone in this component; stays `1` (disjoint).
                } else {
                    state[a.3 as usize] = 2;
                    state[b.3 as usize] = 2;
                    any_clustered = true;
                }
            } else {
                let cluster = &mut items[start..end];
                cluster.sort_unstable_by(|a, b| b.3.cmp(&a.3));
                cluster_spans.0.clear();
                let mut survivors = 0usize;
                let mut last_survivor = 0usize;
                for &(_, at, end_at, idx) in cluster.iter() {
                    if !cluster_spans.covers(at, end_at) {
                        cluster_spans.add(at, end_at, scratch);
                        survivors += 1;
                        last_survivor = idx as usize;
                    } else {
                        state[idx as usize] = 0;
                        kept_count -= 1;
                    }
                }
                if survivors >= 2 {
                    for &(_, _, _, idx) in cluster.iter() {
                        if state[idx as usize] != 0 {
                            state[idx as usize] = 2;
                        }
                    }
                    any_clustered = true;
                } else if survivors == 1 {
                    // Only one copy survived in this component: disjoint in pass 2.
                    state[last_survivor] = 1;
                }
            }
            start = end;
        }

        if kept_count == 0 {
            return (Vec::new(), false);
        }
        if !any_clustered {
            let mut only = Vec::with_capacity(kept_count);
            for (i, &st) in state.iter().enumerate() {
                if st != 0 {
                    only.push(i);
                }
            }
            return (vec![only], false);
        }

        // General pass 2: only clustered copies (`state == 2`) touch `run_map`.
        // Generation tagging avoids freeing `BTreeMap`s on every run split.
        *gen_ctr = gen_ctr.wrapping_add(1);
        if *gen_ctr == 0 {
            run_map.clear();
            *gen_ctr = 1;
        }
        let mut cur_gen = *gen_ctr;
        let mut runs: Vec<Vec<usize>> = Vec::new();
        for i in 0..n {
            let st = state[i];
            if st == 0 {
                continue;
            }
            if st == 1 {
                if runs.is_empty() {
                    runs.push(Vec::new());
                }
                runs.last_mut().unwrap().push(i);
                continue;
            }
            let (to, at, len) = get(i);
            let end_at = at + len;
            let conflict = runs.is_empty()
                || run_map
                    .get(&to)
                    .is_some_and(|g| g.gen_id == cur_gen && g.spans.meets(at, end_at));
            if conflict {
                runs.push(Vec::new());
                *gen_ctr = gen_ctr.wrapping_add(1);
                if *gen_ctr == 0 {
                    run_map.clear();
                    *gen_ctr = 1;
                }
                cur_gen = *gen_ctr;
            }
            let entry = run_map.entry(to).or_default();
            if entry.gen_id != cur_gen {
                entry.spans.0.clear();
                entry.gen_id = cur_gen;
            }
            entry.spans.add(at, end_at, scratch);
            runs.last_mut().unwrap().push(i);
        }
        if run_map.capacity().saturating_mul(std::mem::size_of::<(usize, GenSpans)>()) > KEEP_BYTES {
            run_map.clear();
            run_map.shrink_to_fit();
        }
        (runs, false)
    })
}

#[cfg(test)]
mod copy_runs_tests {
    use super::*;

    fn copy_runs_core(n: usize, get: impl Fn(usize) -> (usize, u64, u64)) -> Vec<Vec<usize>> {
        let (mut runs, ordered) = plan_copy_runs(n, true, &get);
        if ordered {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].len(), n);
            for pair in runs[0].windows(2) {
                let (to, at, len) = get(pair[0]);
                let (next, start, _) = get(pair[1]);
                assert!(to < next || (to == next && at + len <= start));
            }
            runs[0].sort_unstable();
        }
        assert_eq!(plan_copy_runs(n, false, get), (runs.clone(), false));
        runs
    }

    #[test]
    fn reuse_destination_order_only_for_independent_batches() {
        let mut c = [(2, 0, 8), (1, 8, 8), (1, 0, 8), (2, 8, 8)];
        assert_eq!(plan_copy_runs(4, true, |i| c[i]), (vec![vec![2, 1, 0, 3]], true));
        assert_eq!(plan_copy_runs(2, true, |i| c[i]), (vec![vec![0, 1]], false));
        for len in [0, 9, 16] {
            c[2].2 = len;
            assert_eq!(plan_copy_runs(4, true, |i| c[i]), (copy_runs_ref(&c), false));
        }
    }

    fn copy_runs_ref(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
        if copies.is_empty() {
            return Vec::new();
        }
        if copies.len() == 1 {
            return vec![vec![0]];
        }
        let mut later: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
        let mut kept = vec![false; copies.len()];
        let mut scratch = Vec::new();
        for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
            let later = later.entry(to).or_default();
            if !later.covers(at, at + len) {
                kept[i] = true;
                later.add(at, at + len, &mut scratch);
            }
        }
        let mut runs: Vec<Vec<usize>> = Vec::new();
        let mut run: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
        for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
            if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
                runs.push(Vec::new());
                run.clear();
            }
            run.entry(to).or_default().add(at, at + len, &mut scratch);
            if let Some(last) = runs.last_mut() {
                last.push(i);
            }
        }
        runs
    }

    #[test]
    fn copy_runs_matches_reference_fuzz() {
        let mut seed: u64 = 0x1234_5678_9ABC_DEF0;
        let mut next = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let fixed: Vec<Vec<(usize, u64, u64)>> = vec![
            vec![],
            vec![(1, 0, 16)],
            vec![(1, 0, 20), (1, 0, 10), (1, 10, 10)],
            vec![(1, 5, 10), (1, 0, 10), (1, 10, 10)],
            vec![(1, 0, 10), (1, 10, 10), (1, 5, 10)],
            vec![(1, 5, 0), (1, 0, 5), (1, 5, 10)],
            vec![(1, 0, 5), (1, 5, 0), (1, 5, 10)],
            vec![(1, 0, 10), (2, 0, 10), (1, 0, 10), (3, 0, 10)],
        ];
        for case in &fixed {
            let expected = copy_runs_ref(case);
            let actual = copy_runs_core(case.len(), |i| case[i]);
            assert_eq!(actual, expected, "fixed case failed: {case:?}");
        }
        for _ in 0..2000 {
            let n = (next() % 40) as usize;
            let bufs = 1 + (next() % 5) as usize;
            let max_off = 1 + (next() % 64);
            let mut case = Vec::with_capacity(n);
            for _ in 0..n {
                let to = 1 + (next() as usize % bufs);
                let at = next() % max_off;
                let len = if next() % 20 == 0 { 0 } else { 1 + (next() % 16) };
                case.push((to, at, len));
            }
            let expected = copy_runs_ref(&case);
            let actual = copy_runs_core(case.len(), |i| case[i]);
            assert_eq!(actual, expected, "fuzz case failed: {case:?}");
        }
    }
}

/// The report's line of the copy queue, per frame: copies and
/// megabytes by [`CopyClass`], lists and fence signals, and the host
/// submissions put behind it ([`Host::behind_copies`]) with those it had
/// not reached. Said only when there is something to say.
pub(crate) fn copy_line(frames: f64) {
    let c: [u64; 2 * COPY_CLASSES + 2] = std::array::from_fn(|i| COPY_COUNTS[i].swap(0, Ordering::Relaxed));
    let waits = COPY_WAITS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    if c.iter().all(|&v| v == 0) && waits == [0, 0] {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let class = |k: CopyClass| (n(c[2 * k as usize]), mb(c[2 * k as usize + 1]));
    let [h, o, t, w] = [CopyClass::Heap, CopyClass::Object, CopyClass::Taken, CopyClass::Pieces].map(class);
    tracing::debug!(
        "the copy queue per frame: copies sent (MB) of the fed graphics heap {:.1} ({:.2}), of buffer objects {:.1} \
         ({:.2}), of taken buffers {:.1} ({:.2}), of pieces {:.1} ({:.2}); {:.1} lists, {:.1} fence \
         signals; host submissions put behind it {:.1}, of them {:.1} it had not reached",
        h.0,
        h.1,
        o.0,
        o.1,
        t.0,
        t.1,
        w.0,
        w.1,
        n(c[COPY_LIST_COUNT]),
        n(c[COPY_SIGNAL_COUNT]),
        n(waits[0]),
        n(waits[1]),
    );
}

/// A retired object, dropped on whatever thread finishes the submission.
struct Retired(#[allow(dead_code)] Box<dyn std::any::Any>);
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// [`now_ms`] as it was last moved ([`tick`]): at every submission, at
/// every frame begun and every 100 ms by the thread that watches for stalls
/// (`crate::stall`). 0: not moved yet. A host object is noted as used at
/// every bind that names it (a run's profile: the clock was 4% of the
/// recording threads' samples), for an idle time of seconds.
static COARSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Moves [`COARSE_MS`] to the clock (never back, whichever thread moves it
/// last).
pub(crate) fn tick() {
    COARSE_MS.fetch_max(now_ms(), Ordering::Relaxed);
}

/// Coarse milliseconds since the start (the clock itself until [`tick`]
/// first moves [`COARSE_MS`]).
fn coarse_ms() -> u64 {
    match COARSE_MS.load(Ordering::Relaxed) {
        0 => now_ms(),
        ms => ms,
    }
}

/// This moment, for telling later how long ago it was ([`long_ago`]): the
/// frames begun so far (high half, `crate::frame::current`) and tenths of a
/// second since the start, by [`COARSE_MS`] (the clock itself until that is
/// first moved). Host copies of title memory and host textures note when
/// they were last used with it.
pub(crate) fn moment() -> u64 {
    let ms = coarse_ms();
    (crate::frame::current() << 32) | ((ms / 100) & 0xffff_ffff)
}

/// A number no earlier call gave, never 0: what a container of the bind
/// path's takes each time it is emptied (a host list's [`HostList::id`] at
/// its reset), so that a note of the number says "this container, with
/// nothing emptied since", whichever list or state is pooled and used again.
pub(crate) fn fresh_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Notes in `used` that it was used at this [`moment`]: stored only where
/// that changes, so that threads binding the same object within a tenth of
/// a second read its line and leave it shared.
pub(crate) fn note_used(used: &std::sync::atomic::AtomicU64) {
    let now = moment();
    if used.load(Ordering::Relaxed) != now {
        used.store(now, Ordering::Relaxed);
    }
}

/// Whether `moment` lies at least `ms` milliseconds and `frames` frames
/// back. Both: at seconds per frame, what every frame uses is not touched
/// for seconds, and at many frames per second not for many frames. (A title
/// that never waits for frames has no frame count: nothing is then idle.)
pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

/// Available physical RAM on the host in bytes, from `GlobalMemoryStatusEx`.
pub(crate) fn available_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

/// Effective idle timeout (in milliseconds) for system-RAM caches (loose
/// shadows), scaled down
/// when free physical RAM is low. Never returns less than 2,000 ms.
pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// How many references are held on a host object (its COM count): ours
/// all, since the host's views and commands hold none. A buffer or texture
/// with one is held by its owner alone: no descriptor slot keeps it
/// (`HostHeap::kept`) and no list (`HostList::keep`).
pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown` (query, add a reference, release one); the pair leaves the
    // count as it was, and the release returns it. The first is not called.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

/// One sweep at a time ([`Host::sweep_before_submit`]): `None` while another
/// thread sweeps.
fn try_enter_sweep(flag: &std::sync::atomic::AtomicBool) -> Option<SweepGuard<'_>> {
    if flag.swap(true, Ordering::Acquire) { None } else { Some(SweepGuard(flag)) }
}

/// Lets the sweep's flag go when dropped (also on a panic).
struct SweepGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for SweepGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Once a second, before a submission starts: lets go of what nothing
/// names any more (copies of windows of title memory).
fn sweep() {
    tick();
    // Card pressure, once a frame at most (`crate::cardmem`): staged
    // held-free release, then byte-capped cold-copy demotion, before
    // the submission this sweep precedes and outside its lock.
    crate::cardmem::pressure_sweep();
    // Staged views, every few frames (`crate::descriptor::stage`).
    crate::descriptor::stage::sweep();
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 1000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    crate::pipeline::save_lists_soon();
    crate::shadow::let_go_idle();
    trim_card_fetched(coarse_ms());
}

/// Whether a card-fetch buffer last used at `used` (coarse ms) has been idle
/// for `idle` ms or more at `now`.
fn fetch_idle(used: u64, now: u64, idle: u64) -> bool {
    now.saturating_sub(used) >= idle
}

/// Lets go of the buffer the card's pieces are fetched to ([`CardWork::fetched`])
/// once it has not been used for a while: it is only ever used inside
/// [`Host::card_back`], under the `CARD_WORK` lock, and that waits for the
/// fetch's copy to finish before it returns, so a buffer found with the lock
/// free has no copy to it on the card. The lock is only tried: a fetch in
/// progress means there is nothing to trim, and the sweep must not stall
/// behind that wait; the next sweep looks again.
fn trim_card_fetched(now: u64) {
    let dropped = {
        let mut guard = match CARD_WORK.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let Some(work) = guard.as_mut() else {
            return;
        };
        if work.fetched.is_some() && fetch_idle(work.fetched_used, now, ram_idle_ms(available_physical_ram())) {
            work.fetched.take()
        } else {
            None
        }
    };
    // Released outside the lock.
    drop(dropped);
}

/// The number of the last submission finished (waited for, or landed).
pub(crate) fn finished() -> u64 {
    FINISHED.load(Ordering::Acquire)
}

/// The number of the last submission started.
pub(crate) fn started() -> u64 {
    STARTED.load(Ordering::Acquire)
}

/// `LARP_NOTE_BUFFERS=1`: whether host objects of 1 MiB or more are
/// logged as they are made and as they go ([`note_buffer`], [`note_texture`]).
fn notes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_NOTE_BUFFERS").is_some_and(|v| v == "1"))
}

/// `LARP_NOTE_BUFFERS=1`: a log line for each host buffer of 1 MiB or
/// more as it is made (what it is for, its size, its address on the card),
/// and one as the host destroys it ([`Gone`]), to name the objects whose
/// memory a fault report's address lay in: the report lists every range
/// that ever held the address, with the times it was bound and unbound.
pub(crate) fn note_buffer(what: &'static str, buffer: &ID3D12Resource, size: u64) {
    if size < (1 << 20) || !notes_on() {
        return;
    }
    // SAFETY: a plain query of a buffer.
    let at = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(what, size, at = format_args!("{at:#x}"), "noted host objects: a buffer made");
    Gone::attach(buffer, what, format!("size={size} at={at:#x}"));
}

/// `LARP_NOTE_BUFFERS=1`: as [`note_buffer`], for a host texture of 1 MiB
/// or more (by the host's allocation size). D3D12 gives a texture no address
/// on the card: the fault report names its range by the image's size, levels
/// and format, so its line gives those.
pub(crate) fn note_texture(what: &'static str, texture: &ID3D12Resource) {
    if !notes_on() {
        return;
    }
    let Some(host) = host() else { return };
    // SAFETY: plain queries of a live texture and the device.
    let (desc, size) = unsafe {
        let desc = texture.GetDesc();
        (desc, host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes)
    };
    if size < (1 << 20) {
        return;
    }
    let shape = format!(
        "size={size} {}x{}x{} levels={} format={} flags={:#x}",
        desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0, desc.Flags.0
    );
    tracing::debug!(what, "noted host objects: a texture made, {shape}");
    Gone::attach(texture, what, shape);
}

/// What a noted host object was, logged when the host destroys the object:
/// kept as private data of the object, which the host releases when it
/// destroys it, after it gave back the object's memory (vkd3d-proton
/// `d3d12_resource_destroy`, as D3D12 does). A minimal COM object: its first
/// field is the table of `IUnknown`'s three methods.
#[repr(C)]
struct Gone {
    methods: &'static GoneMethods,
    refs: AtomicU32,
    what: &'static str,
    shape: String,
    /// The object, as [`LET_GO`] has it.
    #[cfg(feature = "diagnostics")]
    object: usize,
}

#[repr(C)]
struct GoneMethods {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows::core::GUID, *mut *mut std::ffi::c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
}

/// The key of [`Gone`] in an object's private data.
const GONE_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f14);

static GONE_METHODS: GoneMethods = GoneMethods { query: Gone::query, add_ref: Gone::add_ref, release: Gone::release };

impl Gone {
    /// Gives `object` a [`Gone`] that logs `what` and `shape` when the host
    /// destroys it.
    fn attach(object: &ID3D12Resource, what: &'static str, shape: String) {
        Gone::attach_as(object, &GONE_KEY, what, shape);
    }

    /// [`Gone::attach`] under `key`: an object has one `Gone` for each key.
    fn attach_as(object: &ID3D12Resource, key: &windows::core::GUID, what: &'static str, shape: String) {
        let gone = Box::into_raw(Box::new(Gone {
            methods: &GONE_METHODS,
            refs: AtomicU32::new(1),
            what,
            shape,
            #[cfg(feature = "diagnostics")]
            object: object.as_raw() as usize,
        }));
        // SAFETY: a COM object of ours, its first field its method table;
        // the `IUnknown` made here owns the reference it was made with.
        let unknown = unsafe { windows::core::IUnknown::from_raw(gone.cast()) };
        // SAFETY: a plain call on a live object; the host takes a reference
        // of its own.
        if let Err(e) = unsafe { object.SetPrivateDataInterface(key, &unknown) } {
            tracing::warn!(error = %e, what, "noted host objects: one takes no private data; its end is not said");
        }
    }

    unsafe extern "system" fn query(
        this: *mut std::ffi::c_void,
        iid: *const windows::core::GUID,
        out: *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller passes an interface id and a place for the answer.
        unsafe {
            if !iid.is_null() && *iid == windows::core::IUnknown::IID {
                Gone::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        unsafe { &*this.cast::<Gone>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        let left = unsafe { &*this.cast::<Gone>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `attach`.
            let gone = unsafe { Box::from_raw(this.cast::<Gone>()) };
            #[cfg(feature = "diagnostics")]
            if gone.what == crate::shows::WHAT {
                crate::shows::gone(gone.object, &gone.shape);
                return left;
            }
            tracing::debug!(what = gone.what, "noted host objects: one gone, {}", gone.shape);
            #[cfg(feature = "diagnostics")]
            if gone.what == LET_GO_WHAT {
                let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = let_go.as_mut() {
                    map.remove(&gone.object);
                    LET_GO_N.store(map.len(), Ordering::Relaxed);
                }
            }
        }
        left
    }
}

/// The key of `crate::shows`'s [`Gone`] in an object's private data.
#[cfg(feature = "diagnostics")]
const SHOWN_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f16);

/// Diagnostics (`crate::shows`): `object`, written into a descriptor for
/// the first time, tells that record its end, with `shape`.
#[cfg(feature = "diagnostics")]
pub(crate) fn watch_shown(object: &ID3D12Resource, shape: String) {
    Gone::attach_as(object, &SHOWN_KEY, crate::shows::WHAT, shape);
}

/// Diagnostics: the host textures a freed slot's host slot showed when it
/// was made null with the slot still held back from the title's pool
/// (`crate::descriptor::host`, `HostHeap::make_from`; `crate::slotfree`),
/// by the object's address with what was said of it, from that null until
/// the host destroys the texture ([`Gone`] under [`LET_GO_KEY`]). A card
/// fault's dump has named destroyed textures of the sizes such nulls let
/// go, read by a program half a minute after: the lines say whether the
/// null is what ends the texture (who else holds it then), when the host
/// destroys it, and whether a slot is made of it again in between
/// ([`shown_after_let_go`]); named objects carry the null in their name,
/// so a dump says whether its texture is one of these.
#[cfg(feature = "diagnostics")]
static LET_GO: Mutex<Option<FastMap<usize, String>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static LET_GO_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
const LET_GO_WHAT: &str = "a texture let go at a held slot's null";
/// The key of [`LET_GO`]'s [`Gone`] in a texture's private data.
#[cfg(feature = "diagnostics")]
const LET_GO_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f15);

/// Diagnostics ([`LET_GO`]): the host slot `slot` of the title slot at
/// `handle` is made null while the title's pool has not the slot back, and
/// lets go of `texture`, which it showed (the caller holds `texture` by a
/// reference of its own beside the slot's). `others`: the other slots of
/// the heap that keep the texture, how many and the first of them; asked
/// only when something beside the slot holds it, and at most
/// [`LET_GO_LOOKS`] times a frame (it walks the heap's slots).
#[cfg(feature = "diagnostics")]
pub(crate) fn let_go_at_null(texture: &ID3D12Resource, slot: u32, handle: u64, showed: &str, others: impl FnOnce() -> (usize, Vec<u32>)) {
    /// The walks of the heap a frame, and the lines since the start.
    const LET_GO_LOOKS: u64 = 8;
    const LET_GO_SAID: u64 = 4000;
    static LOOKS: Mutex<(u64, u64)> = Mutex::new((u64::MAX, 0));
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let raw = texture.as_raw() as usize;
    let frame = crate::frame::current();
    // (The slot's reference and the caller's.)
    let beside = references(texture).saturating_sub(2);
    // SAFETY: a plain query of a live texture.
    let d = unsafe { texture.GetDesc() };
    let shape = format!(
        "{}x{}x{} levels={} format={} flags={:#x}",
        d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0
    );
    let slots = if beside == 0 {
        "none looked for".to_string()
    } else {
        let look = {
            let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
            if looks.0 != frame {
                *looks = (frame, 0);
            }
            looks.1 += 1;
            looks.1 <= LET_GO_LOOKS
        };
        if look {
            let (n, first) = others();
            format!("{n} {first:?}")
        } else {
            "not looked for (the frame's walks are spent)".to_string()
        }
    };
    let said = format!(
        "slot {slot} at {handle:#x}, frame {frame}, {shape}, object {raw:#x}; it showed {showed}; references beside the slot's {beside} (other slots of the heap, lists, staged views, the texture's owner); other slots that keep it: {slots}"
    );
    let first = {
        let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
        let map = let_go.get_or_insert_with(Default::default);
        let first = map.insert(raw, said.clone()).is_none();
        LET_GO_N.store(map.len(), Ordering::Relaxed);
        first
    };
    if SAID.fetch_add(1, Ordering::Relaxed) < LET_GO_SAID {
        tracing::trace!("freed view slots: a held slot's null lets go of a host texture{}: {said}", if first { "" } else { " (let go by another such null before)" });
    }
    if first {
        name(texture, || format!("let go at null: slot {slot} frame {frame} {shape}"));
        Gone::attach_as(texture, &LET_GO_KEY, LET_GO_WHAT, said);
    }
}

/// Diagnostics ([`LET_GO`]): host slot `slot` is made of `texture`; said
/// if a held slot's null let go of that texture and the host has not
/// destroyed it since.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_after_let_go(texture: &ID3D12Resource, slot: u32, by: &str) {
    if LET_GO_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(said) = let_go.as_ref().and_then(|map| map.get(&(texture.as_raw() as usize)))
        && SAID.fetch_add(1, Ordering::Relaxed) < 400
    {
        tracing::debug!(
            "freed view slots: slot {slot} is made ({by}) of a host texture a held slot's null let go of (frame {}): {said}",
            crate::frame::current()
        );
    }
}

/// Drops `object` once every submission running now has finished: at once
/// if none is.
pub(crate) fn retire<T: 'static>(object: T) {
    let started = STARTED.load(Ordering::Acquire);
    if started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    let bucketed = crate::submitwork::bury_inplace();
    RETIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(started, (started, Retired(Box::new(object))), bucketed);
}

/// Bounded background reaper for release-only GPU objects (upload buffers,
/// shadow Arcs) whose `Drop` performs only COM `Release()` / memory free —
/// never completion side effects such as `rt::Remake`. Those stay in
/// [`RETIRED`] and are dropped synchronously by [`bury`]: deferring a
/// completion action would change what later work observes, so the byte
/// budget below applies only to this release-only queue, where dropping
/// later than the fence allows is always safe and dropping earlier never
/// happens (an entry reaches the pending queue only once [`bury`] has
/// taken it as finished, or [`reap_now`] was handed an already-settled
/// object).
///
/// An entry is `(submission waited for, bytes, objects, object)`. `bytes`
/// is the caller's estimate of the memory the drop gives back (0 where
/// unknown) and `objects` how many logical objects one entry holds, so a
/// cohort of zero-byte entries is still bounded by count.
type ReleaseEntry = (u64, usize, usize, Box<dyn std::any::Any + Send>);
static RETIRED_RELEASE: Mutex<Waiting<ReleaseEntry>> = Mutex::new(Waiting::new());
/// Approximate bytes queued for the reaper and not yet dropped (pending
/// plus the chunk in flight), for the legacy whole-batch path's budget.
static REAPER_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const REAPER_BYTE_BUDGET: usize = 64 * 1024 * 1024;

/// One budgeted chunk of destruction: at most this many bytes and objects
/// are dropped at a time by the reaper (a single entry larger than either
/// goes alone — it cannot be split, and holding it back would starve it).
/// At 8 MiB a 64 MiB cohort spreads over at least eight chunks with a
/// yield between them on the below-normal reaper thread, instead of one
/// inline drop on the landing/submit thread.
const REAP_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const REAP_CHUNK_COUNT: usize = 256;
/// Soft bounds on what the pending queue may retain. Past either, the
/// producer helps inline by at most one escalated chunk per call
/// ([`reap_help_len`]) — never the whole excess, and never the whole
/// batch as the old over-budget fallback did. These are soft thresholds,
/// not a hard retention bound: incoming bursts can outpace both helpers.
const REAP_PENDING_BYTE_CAP: usize = 256 * 1024 * 1024;
const REAP_PENDING_COUNT_CAP: usize = 1 << 16;
/// The same caps with the card past its target or commit tight: held-free
/// memory is paging pressure on a 6 GB card, so retention shrinks toward
/// the old 64 MiB budget and the producer starts helping far sooner. The
/// raw signal is used (no latch): flapping the cap only changes when
/// bounded help starts, it frees and re-makes nothing.
const REAP_PRESSED_BYTE_CAP: usize = 64 * 1024 * 1024;
const REAP_PRESSED_COUNT_CAP: usize = 1 << 14;

/// The pending caps for `pressed` (card past target or commit tight).
fn reap_caps(pressed: bool) -> (usize, usize) {
    if pressed {
        (REAP_PRESSED_BYTE_CAP, REAP_PRESSED_COUNT_CAP)
    } else {
        (REAP_PENDING_BYTE_CAP, REAP_PENDING_COUNT_CAP)
    }
}

/// Release-only entries whose fence has passed, waiting for a budgeted
/// chunk, oldest first. FIFO is the age priority: nothing younger is
/// destroyed while something older waits, so no entry can starve behind
/// a stream of small ones; size enters through the byte budget (a large
/// entry consumes a whole chunk) and the caps above.
struct PendingRelease {
    queue: std::collections::VecDeque<ReleaseEntry>,
    bytes: usize,
    count: usize,
}

impl PendingRelease {
    const fn new() -> Self {
        Self {
            queue: std::collections::VecDeque::new(),
            bytes: 0,
            count: 0,
        }
    }

    fn push(&mut self, entry: ReleaseEntry) {
        self.bytes = self.bytes.saturating_add(entry.1);
        self.count = self.count.saturating_add(entry.2);
        self.queue.push_back(entry);
    }

    /// A chunk taken from the front put back there, oldest first, its
    /// accounting restored with it (the requeue paths in
    /// [`queue_release`]): the totals the planners trust stay the sum
    /// of the queue by construction, in one place.
    fn push_front_chunk(&mut self, chunk: Vec<ReleaseEntry>) {
        for entry in chunk.into_iter().rev() {
            self.bytes = self.bytes.saturating_add(entry.1);
            self.count = self.count.saturating_add(entry.2);
            self.queue.push_front(entry);
        }
    }

    /// The oldest `n` entries, taken out.
    fn take_front(&mut self, n: usize) -> Vec<ReleaseEntry> {
        let mut taken = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(entry) = self.queue.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(entry.1);
            self.count = self.count.saturating_sub(entry.2);
            taken.push(entry);
        }
        taken
    }

    /// `(bytes, objects)` of each queued entry, oldest first: what the
    /// budget planners look at, without copying the queue to ask.
    fn meta(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.queue.iter().map(|e| (e.1, e.2))
    }
}

static PENDING_RELEASE: Mutex<PendingRelease> = Mutex::new(PendingRelease::new());
/// Chunks dropped, objects dropped inline by cap/fallback escalation, and
/// the largest pending totals seen: the maxima a play log needs to show
/// whether cohorts still land in one frame.
static REAP_CHUNKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REAP_INLINE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REAP_PENDING_MOST: [std::sync::atomic::AtomicUsize; 2] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
/// At most one budgeted kick chunk is outstanding (in a producer's hand
/// or in the reaper channel): the reaper pulls until the pending queue
/// is empty after every chunk it receives, so one kick is all it needs,
/// and the channel can never accumulate chunks outside the caps. A
/// producer claims the kick under the pending lock; the reaper clears
/// the claim when it receives the chunk (so a reaper that then dies is
/// found disconnected by the next claim, not waited on forever). A
/// producer that finds the claim taken is covered by the kick in flight
/// or by the drain that kick starts; one that takes the claim sends a
/// kick the reaper's receive starts a drain from. No wakeup is lost.
static REAP_KICK_OUTSTANDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Synchronous `RETIRED` completion-action entries dropped in [`bury`],
/// and the most in one bury: the tail this budget deliberately does not
/// spread, measured so it cannot hide behind the release-only numbers.
static BURY_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BURY_MOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Set by a producer that finds the pending queue over its
/// (pressure-aware) caps: the reaper raises itself from below-normal
/// to normal priority while it drains the backlog, then drops back.
/// On a 4C/8T machine a below-normal reaper can otherwise be starved
/// by recorders for as long as the burst lasts, holding held-free
/// memory through a paging episode; normal priority for the drain
/// only is the bounded escalation, never above the frame threads.
static REAP_BOOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the reaper thread's priority (Windows; no-op elsewhere).
fn reaper_priority(boosted: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            THREAD_PRIORITY_NORMAL,
        };
        let priority = if boosted {
            THREAD_PRIORITY_NORMAL
        } else {
            THREAD_PRIORITY_BELOW_NORMAL
        };
        let _ = SetThreadPriority(GetCurrentThread(), priority);
    }
    #[cfg(not(windows))]
    let _ = boosted;
}

pub(crate) fn retire_release<T: Send + 'static>(bytes: usize, object: T) {
    retire_release_counted(bytes, 1, object);
}

/// [`retire_release`] of an object holding `count` logical objects, so
/// the count budget sees a cohort held in one `Vec`. Callers with a
/// large cohort hand it over in chunks (see [`retire_release_batch`])
/// so one entry's drop is itself bounded.
pub(crate) fn retire_release_counted<T: Send + 'static>(bytes: usize, count: usize, object: T) {
    retire_release_batch(vec![(bytes, count.max(1), Box::new(object))]);
}

/// [`retire_release`] of a whole cohort as separate budgeted entries
/// (`(bytes, objects, object)` each, oldest first), stamped and queued
/// together under one lock: splitting a cohort must not let a later
/// chunk drop inline while an earlier one waits, or pay a lock per
/// chunk on the submitting thread.
pub(crate) fn retire_release_batch(entries: Vec<(usize, usize, Box<dyn std::any::Any + Send>)>) {
    if entries.is_empty() {
        return;
    }
    let started = STARTED.load(Ordering::Acquire);
    let finished = FINISHED.load(Ordering::Acquire);
    if started <= finished {
        // Nothing running can use these: their fence has passed, so
        // they go through the budgeted queue like any other cohort
        // instead of dropping whole on this thread at the idle-to-burst
        // boundary. Release-only, so later is safe.
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        queue_release(
            entries
                .into_iter()
                .map(|(bytes, count, object)| (finished, bytes, count.max(1), object))
                .collect(),
        );
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    let bucketed = crate::submitwork::bury_inplace();
    let mut retired = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    for (bytes, count, object) in entries {
        retired.push(started, (started, bytes, count.max(1), object), bucketed);
    }
}

/// How many of the oldest entries (`meta`: `(bytes, objects)` each) one
/// chunk takes under `byte_budget`/`count_budget`: whole entries while
/// both fit, and always at least the oldest, however large, so every
/// chunk makes progress and the queue always drains.
fn reap_chunk_len(
    meta: impl Iterator<Item = (usize, usize)>,
    byte_budget: usize,
    count_budget: usize,
) -> usize {
    let (mut bytes, mut count, mut taken) = (0usize, 0usize, 0usize);
    for (b, c) in meta {
        if taken > 0
            && (bytes.saturating_add(b) > byte_budget || count.saturating_add(c) > count_budget)
        {
            break;
        }
        bytes = bytes.saturating_add(b);
        count = count.saturating_add(c);
        taken += 1;
    }
    taken
}

/// How many of the oldest entries must go now so the rest fit
/// `byte_cap`/`count_cap`. Zero while within both; a single entry over a
/// cap goes too, so retained memory is bounded by the caps plus at most
/// the one entry being handed over.
#[cfg(test)]
fn reap_excess_len(
    meta: impl Iterator<Item = (usize, usize)>,
    mut bytes: usize,
    mut count: usize,
    byte_cap: usize,
    count_cap: usize,
) -> usize {
    let mut taken = 0;
    for (b, c) in meta {
        if bytes <= byte_cap && count <= count_cap {
            break;
        }
        bytes = bytes.saturating_sub(b);
        count = count.saturating_sub(c);
        taken += 1;
    }
    taken
}

/// How many of the oldest entries the producer drops inline itself when
/// the pending queue is over its caps: the excess, but at most one
/// escalated chunk (`help_bytes`/`help_count`, from [`reap_budgets`]),
/// and always at least the oldest entry however large (a single
/// unsplittable entry goes alone). The caps are therefore soft — a hard
/// bound under arbitrary arrival could only be kept by an unbounded
/// inline drop or by backpressuring allocation, and the unbounded drop
/// in the most-loaded frame is the tail this exists to remove. What is
/// guaranteed instead: per `queue_release` call the producer inlines at
/// most one escalated chunk, the reaper drains oldest-first in growing
/// chunks, and every later call helps again while over the cap.
fn reap_help_len(
    meta: impl Iterator<Item = (usize, usize)>,
    mut bytes: usize,
    mut count: usize,
    byte_cap: usize,
    count_cap: usize,
    help_bytes: usize,
    help_count: usize,
) -> usize {
    if bytes <= byte_cap && count <= count_cap {
        return 0;
    }
    // A single pass while holding the queue lock. Do not walk an entire
    // over-cap backlog to choose just the first bounded chunk.
    let (mut used_bytes, mut used_count, mut taken) = (0usize, 0usize, 0usize);
    for (b, c) in meta {
        if taken != 0
            && (used_bytes.saturating_add(b) > help_bytes || used_count.saturating_add(c) > help_count)
        {
            break;
        }
        taken += 1;
        used_bytes = used_bytes.saturating_add(b);
        used_count = used_count.saturating_add(c);
        bytes = bytes.saturating_sub(b);
        count = count.saturating_sub(c);
        if bytes <= byte_cap && count <= count_cap {
            break;
        }
    }
    taken
}

/// The chunk budgets for a pending queue of `bytes`/`count` whose oldest
/// entry waited for submission `oldest_at`, `finished` submissions having
/// finished: the base chunk, doubled while a large cohort is queued and
/// quadrupled once the oldest has waited many submissions past its fence,
/// so a backlog frees memory faster the longer and larger it grows
/// instead of trailing a fixed budget behind a streaming burst.
fn reap_budgets(bytes: usize, count: usize, oldest_at: u64, finished: u64) -> (usize, usize) {
    let mut mult = 1usize;
    if bytes > REAPER_BYTE_BUDGET || count > 32 * REAP_CHUNK_COUNT {
        mult = 2;
    }
    if finished.saturating_sub(oldest_at) >= 16 {
        mult = 4;
    }
    (REAP_CHUNK_BYTES * mult, REAP_CHUNK_COUNT * mult)
}

/// Drops one chunk (never under a lock: a drop may retire more objects)
/// and settles its byte accounting. Every entry handed to the reaper
/// machinery has its bytes added to [`REAPER_BYTES`] exactly once before
/// it can reach here.
fn drop_chunk(chunk: Vec<ReleaseEntry>) {
    if chunk.is_empty() {
        return;
    }
    let bytes = chunk.iter().fold(0usize, |acc, e| acc.saturating_add(e.1));
    REAP_CHUNKS.fetch_add(1, Ordering::Relaxed);
    // Settle the accounting even if a drop panics: a leaked total would
    // throttle the legacy path and falsify the counters for the run.
    struct Settle(usize);
    impl Drop for Settle {
        fn drop(&mut self) {
            if self.0 != 0 {
                REAPER_BYTES.fetch_sub(self.0, Ordering::Relaxed);
            }
        }
    }
    let _settle = Settle(bytes);
    drop(chunk);
}

/// The next budgeted chunk from the pending queue, if any.
fn take_pending_chunk() -> Vec<ReleaseEntry> {
    let mut pending = PENDING_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(oldest) = pending.queue.front() else {
        return Vec::new();
    };
    let (byte_budget, count_budget) = reap_budgets(
        pending.bytes,
        pending.count,
        oldest.0,
        FINISHED.load(Ordering::Acquire),
    );
    let n = reap_chunk_len(pending.meta(), byte_budget, count_budget);
    pending.take_front(n)
}

/// Drops everything pending, chunk by chunk on this thread: the fallback
/// when there is no reaper to spread the work over (spawn failed or the
/// thread died), so destruction is still guaranteed rather than leaked.
fn drain_pending_inline() {
    loop {
        let chunk = take_pending_chunk();
        if chunk.is_empty() {
            return;
        }
        REAP_INLINE.fetch_add(
            chunk.iter().map(|e| e.2 as u64).sum::<u64>(),
            Ordering::Relaxed,
        );
        drop_chunk(chunk);
        std::thread::yield_now();
    }
}

fn reaper_tx() -> Option<&'static std::sync::mpsc::SyncSender<Vec<ReleaseEntry>>> {
    static TX: OnceLock<Option<std::sync::mpsc::SyncSender<Vec<ReleaseEntry>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<ReleaseEntry>>(64);
        std::thread::Builder::new()
            .name("larp-reaper".into())
            .spawn(move || {
                reaper_priority(false);
                while let Ok(chunk) = rx.recv() {
                    // The kick is no longer outstanding (see
                    // `REAP_KICK_OUTSTANDING`): a producer may claim
                    // the next one while this drain runs, which bounds
                    // the channel to one budgeted chunk.
                    REAP_KICK_OUTSTANDING.store(false, Ordering::Release);
                    if REAP_BOOST.swap(false, Ordering::AcqRel) {
                        reaper_priority(true);
                    }
                    drop_chunk(chunk);
                    // Keep pulling budgeted chunks until the pending
                    // queue is empty, yielding between them: eventual
                    // destruction does not depend on another submission
                    // landing to kick the reaper again.
                    loop {
                        if REAP_BOOST.swap(false, Ordering::AcqRel) {
                            reaper_priority(true);
                        }
                        let chunk = take_pending_chunk();
                        if chunk.is_empty() {
                            break;
                        }
                        std::thread::yield_now();
                        drop_chunk(chunk);
                    }
                    // Backlog drained: back below the frame threads.
                    reaper_priority(false);
                }
            })
            .ok()
            .map(|_| tx)
    })
    .as_ref()
}

/// Hands fence-passed release-only entries to destruction. With the
/// budget on they join the pending queue and are destroyed in
/// byte/count-budgeted chunks by the reaper, oldest first; at most one
/// kick chunk is ever outstanding ([`REAP_KICK_OUTSTANDING`]), so the
/// channel holds nothing outside the caps' accounting. Over the
/// (pressure-aware) caps the producer helps inline by at most one
/// escalated chunk per call ([`reap_help_len`]); a missing or dead
/// reaper drains pending inline in budgeted chunks rather than
/// leaking. With `LARP_REAP_BUDGET=0` the old whole-batch behaviour is
/// kept for A/B, and with `LARP_OPT_RELEASE_HELD=0` everything drops
/// inline as before.
fn queue_release(entries: Vec<ReleaseEntry>) {
    if entries.is_empty() {
        return;
    }
    if !crate::perf_flags::opt_release_held() {
        drop(entries);
        return;
    }
    if !crate::perf_flags::reap_budget() {
        legacy_queue_release(entries);
        return;
    }
    let batch_bytes = entries
        .iter()
        .fold(0usize, |acc, e| acc.saturating_add(e.1));
    REAPER_BYTES.fetch_add(batch_bytes, Ordering::Relaxed);
    // Retention shrinks under pressure (the 6 GB case): the raw card /
    // commit signals, both plain atomic reads, no lock taken.
    let pressed = crate::cardmem::room().1 == Some(0) || crate::commitmem::tight();
    let (byte_cap, count_cap) = reap_caps(pressed);
    let (help, kick) = {
        let mut pending = PENDING_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
        for entry in entries {
            pending.push(entry);
        }
        REAP_PENDING_MOST[0].fetch_max(pending.bytes, Ordering::Relaxed);
        REAP_PENDING_MOST[1].fetch_max(pending.count, Ordering::Relaxed);
        let oldest = pending.queue.front().map_or(0, |e| e.0);
        let (byte_budget, count_budget) = reap_budgets(
            pending.bytes,
            pending.count,
            oldest,
            FINISHED.load(Ordering::Acquire),
        );
        // Bounded inline help: at most one escalated chunk of the
        // oldest excess, however large the batch that arrived.
        let over = reap_help_len(
            pending.meta(),
            pending.bytes,
            pending.count,
            byte_cap,
            count_cap,
            byte_budget,
            count_budget,
        );
        let help = pending.take_front(over);
        // Claim the single outstanding kick, if the reaper is not
        // already owed one and anything remains to drain.
        let kick =
            if !pending.queue.is_empty() && !REAP_KICK_OUTSTANDING.swap(true, Ordering::AcqRel) {
                let n = reap_chunk_len(pending.meta(), byte_budget, count_budget);
                pending.take_front(n)
            } else {
                Vec::new()
            };
        (help, kick)
    };
    // Send the kick before dropping the help inline: a panicking drop
    // must not strand the pending queue with no kick owed, and
    // release-only drops may be reordered by this much safely.
    let mut drain_inline = false;
    if !kick.is_empty() {
        match reaper_tx() {
            Some(tx) => match tx.try_send(kick) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(chunk)) => {
                    // The reaper is behind, not absent: put the chunk
                    // back at the front for its own pull. The claim
                    // stays taken; the chunk already in the channel
                    // starts the drain that reaches these entries.
                    PENDING_RELEASE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_front_chunk(chunk);
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(chunk)) => {
                    REAP_KICK_OUTSTANDING.store(false, Ordering::Release);
                    PENDING_RELEASE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_front_chunk(chunk);
                    drain_inline = true;
                }
            },
            None => {
                // No reaper thread could be spawned.
                REAP_KICK_OUTSTANDING.store(false, Ordering::Release);
                PENDING_RELEASE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_front_chunk(kick);
                drain_inline = true;
            }
        }
    }
    if !help.is_empty() {
        REAP_BOOST.store(true, Ordering::Release);
        REAP_INLINE.fetch_add(
            help.iter().map(|e| e.2 as u64).sum::<u64>(),
            Ordering::Relaxed,
        );
        tracing::debug!(
            objects = help.iter().map(|e| e.2).sum::<usize>(),
            bytes = help.iter().fold(0usize, |acc, e| acc.saturating_add(e.1)),
            pressed,
            chunks = REAP_CHUNKS.load(Ordering::Relaxed),
            inline = REAP_INLINE.load(Ordering::Relaxed),
            pending_most_mb = REAP_PENDING_MOST[0].load(Ordering::Relaxed) >> 20,
            pending_most = REAP_PENDING_MOST[1].load(Ordering::Relaxed),
            "reaper: pending over its cap, one escalated chunk dropped inline"
        );
        drop_chunk(help);
    }
    if drain_inline {
        // No reaper to spread over: drain in budgeted chunks with
        // yields, as the old code dropped inline anyway. This is the
        // one unbounded-total path, and it exists only where the
        // alternative is leaking until process exit.
        drain_pending_inline();
    }
}

/// The pre-budget behaviour (`LARP_REAP_BUDGET=0`): the whole batch to
/// the reaper while it and the queued bytes fit [`REAPER_BYTE_BUDGET`],
/// else the whole batch inline. Kept only as the A/B baseline.
fn legacy_queue_release(entries: Vec<ReleaseEntry>) {
    let batch_bytes = entries
        .iter()
        .fold(0usize, |acc, e| acc.saturating_add(e.1));
    if batch_bytes <= REAPER_BYTE_BUDGET
        && let Some(tx) = reaper_tx()
    {
        let prev = REAPER_BYTES.fetch_add(batch_bytes, Ordering::Relaxed);
        if prev.saturating_add(batch_bytes) <= REAPER_BYTE_BUDGET {
            match tx.try_send(entries) {
                Ok(()) => return,
                Err(std::sync::mpsc::TrySendError::Full(batch))
                | Err(std::sync::mpsc::TrySendError::Disconnected(batch)) => {
                    drop_chunk(batch);
                    return;
                }
            }
        }
        REAPER_BYTES.fetch_sub(batch_bytes, Ordering::Relaxed);
    }
    drop(entries);
}

/// Objects and bytes waiting in the pending reaper queue now.
fn pending_release() -> (usize, usize) {
    let pending = PENDING_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
    (pending.count, pending.bytes)
}

/// Drops what waited for submissions up to `finished`.
/// `RETIRED` (which may hold completion actions like `rt::Remake`) is
/// always dropped synchronously before returning, exactly as before;
/// `RETIRED_RELEASE` (release-only COM uploads/shadows) is handed to
/// [`queue_release`], which destroys it in budgeted chunks on the reaper
/// once its fence has passed — later than here, never earlier.
fn bury(finished: u64) {
    let inplace = crate::submitwork::bury_inplace();
    let done: Vec<(u64, Retired)> = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            Vec::new()
        } else {
            let (done, took) = retired.take(finished, inplace, |(at, _)| *at);
            took.count();
            done
        }
    };
    BURY_DONE.fetch_add(done.len() as u64, Ordering::Relaxed);
    BURY_MOST.fetch_max(done.len(), Ordering::Relaxed);
    drop(done);
    let release_done: Vec<ReleaseEntry> = {
        let mut retired = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            return;
        }
        let (done, took) = retired.take(finished, inplace, |(at, ..)| *at);
        took.count();
        done
    };
    queue_release(release_done);
}

#[cfg(test)]
mod reap_tests {
    use super::{
        PendingRelease, REAP_CHUNK_BYTES, REAP_CHUNK_COUNT, REAP_PENDING_BYTE_CAP,
        REAP_PENDING_COUNT_CAP, REAP_PRESSED_BYTE_CAP, REAP_PRESSED_COUNT_CAP, REAPER_BYTE_BUDGET,
        reap_budgets, reap_caps, reap_chunk_len, reap_excess_len, reap_help_len,
    };

    const MIB: usize = 1024 * 1024;

    #[test]
    fn a_chunk_fits_both_budgets_and_always_progresses() {
        // Bytes bind first.
        assert_eq!(
            reap_chunk_len(
                [(4 * MIB, 1), (4 * MIB, 1), (4 * MIB, 1)].into_iter(),
                8 * MIB,
                256
            ),
            2
        );
        // Count binds first, including zero-byte cohorts.
        assert_eq!(
            reap_chunk_len([(0, 200), (0, 200), (0, 1)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(reap_chunk_len([(0, 1); 300].into_iter(), 8 * MIB, 256), 256);
        // A single oversize entry goes alone rather than starving.
        assert_eq!(
            reap_chunk_len([(64 * MIB, 1), (1, 1)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(
            reap_chunk_len([(0, 100_000), (0, 1)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(reap_chunk_len([].into_iter(), 8 * MIB, 256), 0);
    }

    #[test]
    fn only_the_excess_over_the_caps_goes_inline() {
        let meta = [(100 * MIB, 1), (100 * MIB, 1), (100 * MIB, 1)];
        assert_eq!(
            reap_excess_len(meta.into_iter(), 300 * MIB, 3, 256 * MIB, 1 << 16),
            1
        );
        assert_eq!(
            reap_excess_len(meta.into_iter(), 300 * MIB, 3, 300 * MIB, 1 << 16),
            0
        );
        // Count cap, zero bytes.
        assert_eq!(
            reap_excess_len(
                [(0, 40_000), (0, 40_000)].into_iter(),
                0,
                80_000,
                256 * MIB,
                1 << 16
            ),
            1
        );
        // One entry over the cap alone still goes: retention is bounded.
        assert_eq!(
            reap_excess_len(
                [(512 * MIB, 1)].into_iter(),
                512 * MIB,
                1,
                256 * MIB,
                1 << 16
            ),
            1
        );
        assert_eq!(reap_excess_len([].into_iter(), 0, 0, 0, 0), 0);
    }

    #[test]
    fn budgets_grow_with_backlog_and_age() {
        assert_eq!(
            reap_budgets(0, 0, 10, 10),
            (REAP_CHUNK_BYTES, REAP_CHUNK_COUNT)
        );
        assert_eq!(
            reap_budgets(65 * MIB, 0, 10, 10),
            (2 * REAP_CHUNK_BYTES, 2 * REAP_CHUNK_COUNT)
        );
        assert_eq!(
            reap_budgets(0, 0, 10, 26),
            (4 * REAP_CHUNK_BYTES, 4 * REAP_CHUNK_COUNT)
        );
        // A submission count that went back does not inflate the budget.
        assert_eq!(
            reap_budgets(0, 0, 26, 10),
            (REAP_CHUNK_BYTES, REAP_CHUNK_COUNT)
        );
    }

    #[test]
    fn budgeted_chunks_drain_everything_oldest_first() {
        // A mixed cohort: large, zero-byte many-object, and small entries.
        let mut pending = PendingRelease::new();
        let cohort = [
            (32 * MIB, 1),
            (0, 500),
            (MIB, 3),
            (0, 1),
            (16 * MIB, 2),
            (0, 700),
        ];
        for (i, &(bytes, count)) in cohort.iter().enumerate() {
            pending.push((i as u64, bytes, count, Box::new(i)));
        }
        let mut order = Vec::new();
        let mut chunks = 0;
        while !pending.queue.is_empty() {
            let n = reap_chunk_len(pending.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
            assert!(n >= 1, "every chunk progresses");
            let chunk = pending.take_front(n);
            // Within budget, or a single entry that cannot be split.
            let bytes: usize = chunk.iter().map(|e| e.1).sum();
            let count: usize = chunk.iter().map(|e| e.2).sum();
            assert!(chunk.len() == 1 || (bytes <= REAP_CHUNK_BYTES && count <= REAP_CHUNK_COUNT));
            order.extend(chunk.iter().map(|e| e.0));
            chunks += 1;
            assert!(
                chunks <= cohort.len(),
                "drains in at most one chunk per entry"
            );
        }
        assert_eq!(
            order,
            [0, 1, 2, 3, 4, 5],
            "oldest first, nothing starved or leaked"
        );
        assert_eq!((pending.bytes, pending.count), (0, 0));
    }
    #[test]
    fn chunk_exact_fit_is_taken_and_one_over_is_not() {
        // Exactly at both budgets: taken. One byte / one object over: not.
        assert_eq!(
            reap_chunk_len(
                [(4 * MIB, 128), (4 * MIB, 128), (1, 1)].into_iter(),
                8 * MIB,
                256
            ),
            2
        );
        assert_eq!(
            reap_chunk_len([(4 * MIB, 1), (4 * MIB + 1, 1)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(
            reap_chunk_len([(0, 255), (0, 2)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(
            reap_chunk_len([(0, 255), (0, 1), (0, 1)].into_iter(), 8 * MIB, 256),
            2
        );
    }

    #[test]
    fn chunk_with_zero_budgets_still_progresses() {
        // Defensive: even a (hypothetical) zero budget must not wedge the queue.
        assert_eq!(
            reap_chunk_len([(0, 0), (0, 0)].into_iter(), 0, 0),
            2,
            "zero-size entries fit a zero budget"
        );
        assert_eq!(reap_chunk_len([(0, 0), (0, 1)].into_iter(), 0, 0), 1);
        assert_eq!(reap_chunk_len([(MIB, 1)].into_iter(), 0, 0), 1);
    }

    #[test]
    fn oversized_behind_a_small_entry_goes_alone_next() {
        // FIFO: the small head is not held hostage, and the oversized entry
        // is not split or skipped once it reaches the head.
        let mut p = PendingRelease::new();
        p.push((0, MIB, 1, Box::new(0u64)));
        p.push((1, 512 * MIB, 1, Box::new(1u64)));
        p.push((2, MIB, 1, Box::new(2u64)));
        let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
        assert_eq!(p.take_front(n).iter().map(|e| e.0).collect::<Vec<_>>(), [0]);
        let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
        assert_eq!(n, 1, "oversized entry alone, however far over budget");
        assert_eq!(p.take_front(n).iter().map(|e| e.0).collect::<Vec<_>>(), [1]);
        let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
        assert_eq!(p.take_front(n).iter().map(|e| e.0).collect::<Vec<_>>(), [2]);
        // Saturating arithmetic: absurd caller estimates cannot wrap.
        assert_eq!(
            reap_chunk_len([(usize::MAX, usize::MAX), (1, 1)].into_iter(), 8 * MIB, 256),
            1
        );
        assert_eq!(
            reap_excess_len(
                [(usize::MAX, 1)].into_iter(),
                usize::MAX,
                1,
                256 * MIB,
                1 << 16
            ),
            1
        );
    }

    #[test]
    fn budgets_at_their_exact_thresholds() {
        let base = (REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
        // Backlog: strictly over 64 MiB / 8,192 objects doubles; at, does not.
        assert_eq!(
            reap_budgets(REAPER_BYTE_BUDGET, 32 * REAP_CHUNK_COUNT, 10, 10),
            base
        );
        assert_eq!(
            reap_budgets(REAPER_BYTE_BUDGET + 1, 0, 10, 10),
            (2 * REAP_CHUNK_BYTES, 2 * REAP_CHUNK_COUNT)
        );
        assert_eq!(
            reap_budgets(0, 32 * REAP_CHUNK_COUNT + 1, 10, 10),
            (2 * REAP_CHUNK_BYTES, 2 * REAP_CHUNK_COUNT)
        );
        // Age: 15 submissions past the fence does not quadruple; 16 does,
        // and age wins over (does not stack with) the backlog doubling.
        assert_eq!(reap_budgets(0, 0, 10, 25), base);
        assert_eq!(
            reap_budgets(0, 0, 10, 26),
            (4 * REAP_CHUNK_BYTES, 4 * REAP_CHUNK_COUNT)
        );
        assert_eq!(
            reap_budgets(usize::MAX, usize::MAX, 10, 26),
            (4 * REAP_CHUNK_BYTES, 4 * REAP_CHUNK_COUNT)
        );
    }

    #[test]
    fn excess_is_the_minimal_oldest_prefix_satisfying_both_caps() {
        // Byte cap satisfied after 1, count cap only after 3: both must hold.
        let meta = [
            (200 * MIB, 1_000),
            (100 * MIB, 1_000),
            (10 * MIB, 60_000),
            (10 * MIB, 10_000),
        ];
        let (tb, tc) = (320 * MIB, 72_000);
        let n = reap_excess_len(
            meta.into_iter(),
            tb,
            tc,
            REAP_PENDING_BYTE_CAP,
            REAP_PENDING_COUNT_CAP,
        );
        assert_eq!(n, 3);
        let (rb, rc) = meta[n..]
            .iter()
            .fold((0, 0), |(b, c), e| (b + e.0, c + e.1));
        assert!(rb <= REAP_PENDING_BYTE_CAP && rc <= REAP_PENDING_COUNT_CAP);
        // Minimal: keeping the last excess entry would break a cap.
        assert!(
            rb + meta[n - 1].0 > REAP_PENDING_BYTE_CAP
                || rc + meta[n - 1].1 > REAP_PENDING_COUNT_CAP
        );
        // Exactly at both caps: nothing goes inline.
        assert_eq!(
            reap_excess_len(
                [(REAP_PENDING_BYTE_CAP, REAP_PENDING_COUNT_CAP)].into_iter(),
                REAP_PENDING_BYTE_CAP,
                REAP_PENDING_COUNT_CAP,
                REAP_PENDING_BYTE_CAP,
                REAP_PENDING_COUNT_CAP
            ),
            0
        );
        // One over either cap: that entry goes.
        assert_eq!(
            reap_excess_len(
                [(REAP_PENDING_BYTE_CAP + 1, 0)].into_iter(),
                REAP_PENDING_BYTE_CAP + 1,
                0,
                REAP_PENDING_BYTE_CAP,
                REAP_PENDING_COUNT_CAP
            ),
            1
        );
        assert_eq!(
            reap_excess_len(
                [(0, REAP_PENDING_COUNT_CAP + 1)].into_iter(),
                0,
                REAP_PENDING_COUNT_CAP + 1,
                REAP_PENDING_BYTE_CAP,
                REAP_PENDING_COUNT_CAP
            ),
            1
        );
    }

    #[test]
    fn caps_hold_after_excess_for_a_deterministic_mixed_cohort() {
        // LCG cohort, no rand dependency: after taking the excess prefix,
        // what remains respects both hard caps and order is a strict prefix.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut p = PendingRelease::new();
        for i in 0..2_000u64 {
            let bytes = ((next() % 64) as usize) * MIB / 4; // 0..16 MiB, some 0
            let count = (next() % 300) as usize; // incl. zero-count
            p.push((i, bytes, count, Box::new(i)));
        }
        assert!(
            p.bytes > REAP_PENDING_BYTE_CAP || p.count > REAP_PENDING_COUNT_CAP,
            "cohort must actually exceed a cap: {} B, {}",
            p.bytes,
            p.count
        );
        let n = reap_excess_len(
            p.meta(),
            p.bytes,
            p.count,
            REAP_PENDING_BYTE_CAP,
            REAP_PENDING_COUNT_CAP,
        );
        let excess = p.take_front(n);
        assert_eq!(
            excess.iter().map(|e| e.0).collect::<Vec<_>>(),
            (0..n as u64).collect::<Vec<_>>()
        );
        assert!(
            p.bytes <= REAP_PENDING_BYTE_CAP,
            "pending bytes {} over cap",
            p.bytes
        );
        assert!(
            p.count <= REAP_PENDING_COUNT_CAP,
            "pending count {} over cap",
            p.count
        );
        // Accounting agrees with the entries actually left.
        assert_eq!(p.bytes, p.queue.iter().map(|e| e.1).sum::<usize>());
        assert_eq!(p.count, p.queue.iter().map(|e| e.2).sum::<usize>());
    }

    #[test]
    fn pending_accounting_tracks_push_and_take_front() {
        let mut p = PendingRelease::new();
        p.push((0, 3 * MIB, 2, Box::new(0u64)));
        p.push((1, 0, 500, Box::new(1u64)));
        assert_eq!((p.bytes, p.count, p.queue.len()), (3 * MIB, 502, 2));
        assert_eq!(p.take_front(1).len(), 1);
        assert_eq!((p.bytes, p.count), (0, 500));
        // Taking more than is queued takes what there is, accounting to zero.
        assert_eq!(p.take_front(99).len(), 1);
        assert_eq!((p.bytes, p.count, p.queue.len()), (0, 0, 0));
        assert!(p.take_front(1).is_empty());
    }

    #[test]
    fn descriptor_cohort_of_65537_drains_in_count_chunks() {
        // stage.rs pre-chunks 65,537 ended views into <=256-object entries;
        // at the base count budget each such entry is its own chunk.
        let mut p = PendingRelease::new();
        let mut left = 65_537usize;
        let mut id = 0u64;
        while left > 0 {
            let c = left.min(256);
            p.push((id, 0, c, Box::new(id)));
            left -= c;
            id += 1;
        }
        assert_eq!(p.count, 65_537);
        let (mut chunks, mut objects, mut order) = (0usize, 0usize, Vec::new());
        while !p.queue.is_empty() {
            let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
            assert!(n >= 1);
            let chunk = p.take_front(n);
            assert!(chunk.iter().map(|e| e.2).sum::<usize>() <= REAP_CHUNK_COUNT);
            objects += chunk.iter().map(|e| e.2).sum::<usize>();
            order.extend(chunk.iter().map(|e| e.0));
            chunks += 1;
        }
        assert_eq!((chunks, objects), (257, 65_537));
        assert_eq!(order, (0..257).collect::<Vec<_>>());
        assert_eq!((p.bytes, p.count), (0, 0));
    }

    #[test]
    fn arrivals_between_chunks_do_not_starve_the_oldest() {
        // Producer keeps arriving while the reaper pulls: FIFO order is
        // still the destruction order and every entry is reached.
        let mut p = PendingRelease::new();
        let mut order = Vec::new();
        let mut next_id = 0u64;
        for _round in 0..50 {
            for _ in 0..3 {
                p.push((next_id, 4 * MIB, 1, Box::new(next_id)));
                next_id += 1;
            }
            let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
            order.extend(p.take_front(n).iter().map(|e| e.0));
        }
        while !p.queue.is_empty() {
            let n = reap_chunk_len(p.meta(), REAP_CHUNK_BYTES, REAP_CHUNK_COUNT);
            assert!(n >= 1);
            order.extend(p.take_front(n).iter().map(|e| e.0));
        }
        assert_eq!(order, (0..next_id).collect::<Vec<_>>());
    }

    #[test]
    fn shutdown_style_drain_empties_everything_in_budgeted_chunks() {
        // Model of drain_pending_inline's loop (take_pending_chunk until
        // empty, budgets recomputed per chunk): no new arrivals, so it
        // must terminate with nothing retained, oversized included.
        // NOTE: this models the loop; the real fn uses the global queue.
        let mut p = PendingRelease::new();
        for (i, &(b, c)) in [(64 * MIB, 1), (0, 1_000), (MIB, 1), (0, 1), (32 * MIB, 2)]
            .iter()
            .enumerate()
        {
            p.push((i as u64, b, c, Box::new(i as u64)));
        }
        let (mut order, mut chunks) = (Vec::new(), 0usize);
        loop {
            let Some(oldest) = p.queue.front() else { break };
            let (bb, cb) = reap_budgets(p.bytes, p.count, oldest.0, oldest.0);
            let n = reap_chunk_len(p.meta(), bb, cb);
            assert!(n >= 1, "drain must always progress");
            let chunk = p.take_front(n);
            let (bytes, count) = chunk.iter().fold((0, 0), |(b, c), e| (b + e.1, c + e.2));
            assert!(chunk.len() == 1 || (bytes <= bb && count <= cb));
            order.extend(chunk.iter().map(|e| e.0));
            chunks += 1;
            assert!(chunks <= 5);
        }
        assert_eq!(order, [0, 1, 2, 3, 4]);
        assert_eq!((p.bytes, p.count, p.queue.len()), (0, 0, 0));
    }

    #[test]
    fn inline_help_is_one_escalated_chunk_however_large_the_bury() {
        // A single 1 GiB cohort over the 256 MiB cap: the producer
        // inlines at most the x4 chunk (32 MiB / 1,024 objects), never
        // the ~768 MiB excess in one frame.
        let meta = [(16 * MIB, 1); 64];
        let n = reap_help_len(
            meta.into_iter(),
            1024 * MIB,
            64,
            256 * MIB,
            1 << 16,
            32 * MIB,
            1024,
        );
        assert_eq!(n, 2);
        // Count side: 200k zero-byte objects, help bounded by count.
        let meta = [(0, 1_000); 200];
        let n = reap_help_len(
            meta.into_iter(),
            0,
            200_000,
            256 * MIB,
            1 << 16,
            32 * MIB,
            1024,
        );
        assert_eq!(n, 1, "one 1,000-object entry fits the 1,024 help budget");
        // Within the caps, no help at all.
        assert_eq!(
            reap_help_len(
                [(MIB, 1)].into_iter(),
                MIB,
                1,
                256 * MIB,
                1 << 16,
                32 * MIB,
                1024
            ),
            0
        );
        // A single unsplittable entry over the cap still goes alone:
        // bounded by the entry, which cohort splitting keeps rare.
        assert_eq!(
            reap_help_len(
                [(512 * MIB, 1), (MIB, 1)].into_iter(),
                513 * MIB,
                2,
                256 * MIB,
                1 << 16,
                32 * MIB,
                1024
            ),
            1
        );
    }

    #[test]
    fn caps_shrink_under_pressure() {
        assert_eq!(
            reap_caps(false),
            (REAP_PENDING_BYTE_CAP, REAP_PENDING_COUNT_CAP)
        );
        assert_eq!(
            reap_caps(true),
            (REAP_PRESSED_BYTE_CAP, REAP_PRESSED_COUNT_CAP)
        );
        assert!(REAP_PRESSED_BYTE_CAP < REAP_PENDING_BYTE_CAP);
        assert!(REAP_PRESSED_COUNT_CAP < REAP_PENDING_COUNT_CAP);
    }
}

/// The entries of `waiting` whose submission (`at`) is `finished` or before,
/// taken out, in their order; the others stay, in theirs; both parts made
/// anew (the path without `LARP_SUBMIT_BURY_INPLACE`).
fn take_finished<T>(waiting: &mut Vec<T>, finished: u64, at: impl Fn(&T) -> u64) -> Vec<T> {
    let (done, keep) = std::mem::take(waiting).into_iter().partition(|e| at(e) <= finished);
    *waiting = keep;
    done
}

/// One submission's objects in [`Waiting`]: those that wait for submission
/// `at`, in the order they came, with the order number each came with.
struct Bucket<T> {
    at: u64,
    seqs: Vec<u64>,
    items: Vec<T>,
}

/// What [`Waiting::take`] looked at: objects, and whole submissions'
/// buckets taken (`LARP_SUBMIT_BURY_INPLACE`), for the submission line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Took {
    visited: u64,
    dropped: u64,
    buckets: u64,
}

impl Took {
    fn count(self) {
        crate::submitwork::add(crate::submitwork::BURY_VISITED, self.visited);
        crate::submitwork::add(crate::submitwork::BURY_DONE, self.dropped);
        crate::submitwork::add(crate::submitwork::BURY_BUCKETS, self.buckets);
    }
}

/// Objects waiting for a submission to finish ([`RETIRED`],
/// [`RETIRED_RELEASE`]). Without `LARP_SUBMIT_BURY_INPLACE` one list in the
/// order they came, the whole list walked at each [`bury`]. With it, one
/// bucket per submission waited for, the buckets by submission: submissions
/// finish in their order, so a [`bury`] takes whole buckets from the front
/// while theirs is finished and never looks at the others; its work is what
/// it drops, not what waits. A thread reads the submission count before it
/// takes the lock, so objects may come a little out of submission order:
/// such an object goes into its own submission's bucket (found from the
/// back, where it lies), and the order number it came with puts the
/// objects of several buckets taken at once back in the order they came,
/// the order the one list drops them in.
struct Waiting<T> {
    flat: Vec<T>,
    buckets: std::collections::VecDeque<Bucket<T>>,
    seq: u64,
    len: usize,
}

impl<T> Waiting<T> {
    const fn new() -> Self {
        Self { flat: Vec::new(), buckets: std::collections::VecDeque::new(), seq: 0, len: 0 }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `item`, waiting for submission `at`; into the buckets with `bucketed`.
    fn push(&mut self, at: u64, item: T, bucketed: bool) {
        self.len += 1;
        if !bucketed {
            self.flat.push(item);
            return;
        }
        let seq = self.seq;
        self.seq += 1;
        // From the back: the place is the back or a few buckets before it.
        let mut place = self.buckets.len();
        while place > 0 && self.buckets[place - 1].at > at {
            place -= 1;
        }
        if place > 0 && self.buckets[place - 1].at == at {
            let bucket = &mut self.buckets[place - 1];
            bucket.seqs.push(seq);
            bucket.items.push(item);
        } else {
            self.buckets.insert(place, Bucket { at, seqs: vec![seq], items: vec![item] });
        }
    }

    /// What waits for submission `finished` or before, taken out, in the
    /// order it came; the rest stays. `at` is an entry's submission, for
    /// the one list.
    fn take(&mut self, finished: u64, bucketed: bool, at: impl Fn(&T) -> u64) -> (Vec<T>, Took) {
        // The switch is read once: one kind of storage is ever used.
        debug_assert!(if bucketed { self.flat.is_empty() } else { self.buckets.is_empty() });
        if !bucketed {
            let visited = self.flat.len() as u64;
            let done = take_finished(&mut self.flat, finished, at);
            self.len -= done.len();
            let dropped = done.len() as u64;
            return (done, Took { visited, dropped, buckets: 0 });
        }
        let mut taken: Vec<Bucket<T>> = Vec::new();
        while self.buckets.front().is_some_and(|b| b.at <= finished) {
            taken.extend(self.buckets.pop_front());
        }
        let buckets = taken.len() as u64;
        // The bucket looked at and left, if any.
        let looked = u64::from(!self.buckets.is_empty());
        let done = match taken.len() {
            0 => Vec::new(),
            1 => taken.pop().map(|b| b.items).unwrap_or_default(),
            _ => {
                // In the order they came: as the buckets lie when no object of
                // a later bucket came before one of an earlier one.
                let in_order = taken.windows(2).all(|w| w[0].seqs.last() < w[1].seqs.first());
                if in_order {
                    let n = taken.iter().map(|b| b.items.len()).sum();
                    let mut done = Vec::with_capacity(n);
                    for b in taken {
                        done.extend(b.items);
                    }
                    done
                } else {
                    let mut all: Vec<(u64, T)> = taken.into_iter().flat_map(|b| b.seqs.into_iter().zip(b.items)).collect();
                    all.sort_unstable_by_key(|e| e.0);
                    all.into_iter().map(|e| e.1).collect()
                }
            }
        };
        let visited = done.len() as u64 + looked;
        self.len -= done.len();
        let dropped = done.len() as u64;
        (done, Took { visited, dropped, buckets })
    }
}

#[cfg(test)]
mod bury_tests {
    use super::{Took, Waiting, take_finished};

    fn rng(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    #[test]
    fn buckets_take_what_the_one_list_takes_in_the_same_order() {
        let mut next = rng(0xD1B5_4A32_D192_ED03);
        for _ in 0..300 {
            let mut one: Waiting<(u64, u32)> = Waiting::new();
            let mut buckets: Waiting<(u64, u32)> = Waiting::new();
            let mut started = 1u64;
            let mut id = 0u32;
            for _ in 0..(next() % 60) {
                // Objects of submissions a little out of order, as threads
                // that read the count and then wait for the lock leave them.
                for _ in 0..(next() % 12) {
                    let at = started.saturating_sub(next() % 3);
                    one.push(at, (at, id), false);
                    buckets.push(at, (at, id), true);
                    id += 1;
                }
                started += next() % 3;
                // Finished values from two threads: not always rising.
                let finished = started.saturating_sub(1 + next() % 4);
                let (x, _) = one.take(finished, false, |e| e.0);
                let (y, took) = buckets.take(finished, true, |e| e.0);
                assert_eq!(x, y);
                assert!(y.iter().all(|e| e.0 <= finished));
                assert_eq!(took.dropped, y.len() as u64);
                assert!(took.visited <= took.dropped + 1);
                assert_eq!(one.len(), buckets.len());
            }
            let (x, _) = one.take(u64::MAX, false, |e| e.0);
            let (y, _) = buckets.take(u64::MAX, true, |e| e.0);
            assert_eq!(x, y);
            assert!(one.is_empty() && buckets.is_empty() && buckets.buckets.is_empty());
        }
    }

    #[test]
    fn objects_of_several_buckets_go_in_the_order_they_came() {
        let mut w: Waiting<(u64, char)> = Waiting::new();
        for (at, c) in [(5, 'a'), (4, 'b'), (5, 'c'), (4, 'd'), (6, 'e'), (3, 'f')] {
            w.push(at, (at, c), true);
        }
        assert!(w.take(2, true, |e| e.0).0.is_empty());
        let (done, took) = w.take(5, true, |e| e.0);
        assert_eq!(done.iter().map(|e| e.1).collect::<String>(), "abcdf");
        assert_eq!(took, Took { visited: 6, dropped: 5, buckets: 3 });
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn buckets_look_only_at_what_they_drop() {
        let mut w: Waiting<(u64, u32)> = Waiting::new();
        for i in 0..2000u32 {
            let at = 10 + u64::from(i % 20);
            w.push(at, (at, i), true);
        }
        // Nothing finished: one bucket looked at, nothing more.
        assert_eq!(w.take(9, true, |e| e.0).1, Took { visited: 1, dropped: 0, buckets: 0 });
        let (done, took) = w.take(10, true, |e| e.0);
        assert_eq!(took, Took { visited: 101, dropped: 100, buckets: 1 });
        assert!(done.iter().all(|e| e.0 == 10) && done.windows(2).all(|p| p[0].1 < p[1].1));
        assert_eq!(w.len(), 1900);
    }

    #[test]
    fn without_the_switch_the_one_list_is_walked_as_before() {
        let mut next = rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..200 {
            let mut a: Vec<(u64, u32)> = (0..(next() % 300) as u32).map(|i| (u64::from(i) / 3 + next() % 2, i)).collect();
            let mut w: Waiting<(u64, u32)> = Waiting::new();
            for &e in &a {
                w.push(e.0, e, false);
            }
            let finished = next() % 120;
            let len = a.len() as u64;
            let x = take_finished(&mut a, finished, |e| e.0);
            let (y, took) = w.take(finished, false, |e| e.0);
            assert_eq!(x, y);
            assert_eq!(a, w.flat);
            assert_eq!(took, Took { visited: len, dropped: x.len() as u64, buckets: 0 });
            assert!(x.iter().all(|e| e.0 <= finished) && a.iter().all(|e| e.0 > finished));
        }
    }
}

/// Immediately offloads an already-settled release-only object to the
/// reaper's budgeted queue ([`queue_release`]); the caller has already
/// established that no submission can still use it, so this never
/// destroys earlier than the old inline drop could.
pub(crate) fn reap_now<T: Send + 'static>(bytes: usize, object: T) {
    reap_now_counted(bytes, 1, object);
}

/// [`reap_now`] of an object holding `count` logical objects (a cohort
/// in one `Vec`), so the count budget sees the whole cohort even where
/// its bytes are unknown. Callers with a large cohort should still hand
/// it over in chunks of at most [`REAP_CHUNK_COUNT`] so one entry's drop
/// is itself bounded.
pub(crate) fn reap_now_counted<T: Send + 'static>(bytes: usize, count: usize, object: T) {
    let at = FINISHED.load(Ordering::Acquire);
    queue_release(vec![(at, bytes, count.max(1), Box::new(object))]);
}

/// Objects [`retire`] dropped at once (no submission was running) and
/// kept until a running submission finished, since the start.
static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For the memory line (`crate::shadow::memory_line`): the entries that
/// wait for a submission to finish now ([`RETIRED`], [`RETIRED_RELEASE`]),
/// as before the budget: entries, not logical objects. The pending
/// reaper queue's objects and bytes are [`reaper_report`]'s.
pub(crate) fn retired_waiting() -> usize {
    let retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len();
    retired
        + RETIRED_RELEASE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
}

/// For the memory line: the reaper's state and totals — pending objects
/// and bytes now, the largest pending bytes/objects seen, chunks
/// dropped, objects dropped inline by bounded help or fallback, and
/// the synchronous bury tail ([`BURY_DONE`]/[`BURY_MOST`]) this budget
/// deliberately does not spread. Surfaced unconditionally, so an A/B
/// log proves something even where escalation never fired.
pub(crate) fn reaper_report() -> [u64; 8] {
    let (count, bytes) = pending_release();
    [
        count as u64,
        bytes as u64,
        REAP_PENDING_MOST[0].load(Ordering::Relaxed) as u64,
        REAP_PENDING_MOST[1].load(Ordering::Relaxed) as u64,
        REAP_CHUNKS.load(Ordering::Relaxed),
        REAP_INLINE.load(Ordering::Relaxed),
        BURY_DONE.load(Ordering::Relaxed),
        BURY_MOST.load(Ordering::Relaxed) as u64,
    ]
}

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline creations and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses, in three runs, each came within 5 ms of a
/// pipeline creation that no line of the log tied to them.
static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
const TRAIL_MOST: usize = 96;

/// Microseconds since the first call.
pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
pub(crate) fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

/// Notes something done to the host's objects ([`TRAIL`]).
pub(crate) fn trail(what: impl FnOnce() -> String) {
    let entry = (now_us(), thread_id(), what());
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= TRAIL_MOST {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

/// What the submitting thread is doing now and for how long (the stall
/// observer's report, `crate::stall::say`).
pub(crate) fn submitting_now() -> String {
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    format!(
        "the submitting thread is {phase} (of {} lists) for {:.1} ms",
        SUBMITTING[1].load(Ordering::Relaxed),
        now_us().saturating_sub(SUBMITTING[2].load(Ordering::Relaxed)) as f64 / 1000.0
    )
}

/// What was going on when the host device went: whether a submission was
/// on the card, the pipeline creations running,
/// and the trail.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let phase = SUBMITTING[0].load(Ordering::Relaxed);
    // Submissions sent ahead ([`late`]) run on the card whatever the
    // submitting thread is doing.
    let open = STARTED.load(Ordering::Relaxed).saturating_sub(FINISHED.load(Ordering::Relaxed));
    let card = match (phase, open) {
        (2, _) => String::new(),
        (_, 0) => " (nothing of ours was running on the card)".to_owned(),
        (_, n) => format!(" ({n} submissions started and not finished)"),
    };
    let phase = match phase {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}{card}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    text
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed. Then the flights still in the line, with their
/// lists' pipelines (those the relay took out of it to land are said
/// where it finds the removal, [`Host::relay_land`]); not waited for if
/// another thread holds the line.
pub(crate) fn log_removal_context() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::error!("device removal: {}", removal_context());
    let line = match LINE.try_lock() {
        Ok(line) => line,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            tracing::error!("device removal: the line of flights sent ahead was held by another thread; its flights are not said");
            return;
        }
    };
    let flights = flights_of(&line);
    if !flights.is_empty() {
        say_flights(&flights, "in the line at the removal", 0, true);
    }
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued on either
/// host queue; how much of that while the thread that holds the submission
/// lock was working (the card idle behind us: preparing and copying back
/// are done with the card standing); how long that thread stood waiting for
/// the card; how long both host queues had something of ours to run with
/// neither standing at a wait for the other (the card could run both); and
/// per queue how long it stood at a wait for the other ([`card_clock_held`]).
///
/// Every send of lists to a queue is followed by a signal on a fence of the
/// clock's own for that queue ([`Host::card_sent`]). A thread of the clock
/// per queue waits for the newest signal on it and notes the moment the
/// card reached it with nothing newer sent; the next send to that queue
/// ends that queue's idle stretch.
static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What [`CARD_CLOCK_US`] is measured with.
struct CardClock {
    /// A fence per host queue.
    fences: [ID3D12Fence; 2],
    /// The host's own fence per host queue ([`Host::fences`]), which a
    /// queue's wait for the other names.
    host: [ID3D12Fence; 2],
    state: Mutex<ClockState>,
    /// Per queue: a signal was sent.
    sent: [std::sync::Condvar; 2],
    /// Per queue: a wait for the other queue was put on it.
    waits: [std::sync::Condvar; 2],
}

/// [`CardClock`]'s state.
struct ClockState {
    /// Signals sent so far on each queue's fence.
    sent: [u64; 2],
    /// Per queue, since when the card has reached its last signal (`None`
    /// while something sent to it is not run).
    idle: [Option<std::time::Instant>; 2],
    /// While both are idle: since when, and what [`worked`] said then.
    none: Option<(std::time::Instant, u64)>,
    /// Per queue, the waits for the other queue put on it and not yet
    /// watched, oldest first: the signals sent on its fence before the
    /// wait, and the value of the other queue's host fence it waits for.
    waits: [std::collections::VecDeque<(u64, u64)>; 2],
    /// Per queue, while it stands at a wait for the other queue (what was
    /// sent to it before the wait has run, the other has not reached the
    /// wait's value): since when.
    held: [Option<std::time::Instant>; 2],
    /// While both have something sent and not run and neither stands at a
    /// wait for the other: since when.
    both: Option<std::time::Instant>,
}

/// After a change of a queue's idle or held time: starts or ends the
/// stretch in which both queues run something ([`ClockState::both`]).
fn clock_both(state: &mut ClockState) {
    let on = (0..2).all(|q| state.idle[q].is_none() && state.held[q].is_none());
    if on {
        state.both.get_or_insert_with(std::time::Instant::now);
    } else if let Some(since) = state.both.take() {
        CARD_CLOCK_US[3].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// The clock's second thread for host queue `queue`: for each wait for the
/// other queue put on it, in order, notes from when the queue stands at
/// the wait (what was sent before it has run) until the other queue has
/// reached the wait's value.
fn card_clock_held(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    // An observer wait ([`crate::cardwait::Mode::Observer`]): this thread
    // only measures, so a fence that never signals (a removed device, a
    // hung card) ends the measuring instead of standing here for ever
    // with nothing said. False: stop.
    let reached = |fence: &ID3D12Fence, value: u64| {
        // SAFETY: a plain query; the fence and this thread's event.
        unsafe {
            let Some(done) = crate::cardwait::completed_value(fence.GetCompletedValue()) else { return false };
            if done >= value {
                return true;
            }
            if fence.SetEventOnCompletion(value, event).is_err() {
                return false;
            }
            let wait = larp_core::diag::fence_wait(|| {
                crate::cardwait::wait(
                    event,
                    "the card clock (held)",
                    crate::cardwait::Mode::Observer,
                    &device_removed,
                    &|| {},
                )
            });
            wait == crate::cardwait::Outcome::Completed
        }
    };
    let other = crate::queues::other(queue);
    loop {
        let (before, value) = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            loop {
                if let Some(wait) = state.waits[queue].pop_front() {
                    break wait;
                }
                state = clock.waits[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        if !reached(&clock.fences[queue], before) {
            return;
        }
        // SAFETY: a plain query.
        let Some(done) = crate::cardwait::completed_value(unsafe { clock.host[other].GetCompletedValue() }) else { return };
        if done >= value {
            continue;
        }
        {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held[queue] = Some(std::time::Instant::now());
            clock_both(&mut state);
        }
        let reached = reached(&clock.host[other], value);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.held[queue].take()
            && reached
        {
            CARD_CLOCK_US[4 + queue].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        clock_both(&mut state);
        if !reached {
            return;
        }
    }
}

// SAFETY: fences (free-threaded) behind a lock.
unsafe impl Send for CardClock {}
// SAFETY: as above.
unsafe impl Sync for CardClock {}

/// The clock's thread for host queue `queue`: waits for the newest signal
/// sent to it and notes when the card got there with nothing newer behind
/// it.
fn card_clock_watch(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let other = crate::queues::other(queue);
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            while state.sent[queue] == seen {
                state = clock.sent[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.sent[queue]
        };
        // SAFETY: the clock's fence and this thread's event. An observer
        // wait, as in `card_clock_held`: a fence that never signals ends
        // the measuring, said once, instead of standing here for ever
        // (and a failed arming no longer counts the queue idle).
        let reached = unsafe {
            clock.fences[queue].SetEventOnCompletion(target, event).is_ok()
                && larp_core::diag::fence_wait(|| {
                    crate::cardwait::wait(
                        event,
                        "the card clock",
                        crate::cardwait::Mode::Observer,
                        &device_removed,
                        &|| {},
                    )
                }) == crate::cardwait::Outcome::Completed
        };
        if !reached {
            return;
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sent[queue] == target && state.idle[queue].is_none() {
            let now = std::time::Instant::now();
            state.idle[queue] = Some(now);
            clock_both(&mut state);
            if state.idle[other].is_some() {
                state.none = Some((now, worked()));
            }
        }
    }
}

/// Presents sent ahead ([`late`]), since the last frame-rate line: how many
/// earlier ones the card had not finished at each, how long the swap
/// chain's `Present` took, and how long after that call the present's own
/// flight landed (the card had copied the frame to the back buffer). For
/// the question of how far the title's frames run ahead of the picture.
#[derive(Default)]
struct PresentsAhead {
    /// Presents in the air by the submission they flew as, and when their
    /// `Present` returned.
    flying: std::collections::VecDeque<(u64, std::time::Instant)>,
    presents: u64,
    /// Earlier presents in the air at a present: summed, the most.
    air: (u64, u64),
    /// `Present` calls, microseconds: summed, the longest.
    call: (u64, u64),
    /// From `Present` returning to the flight landing, microseconds:
    /// landings, summed, the longest.
    land: (u64, u64, u64),
}

static PRESENTS_AHEAD: Mutex<Option<PresentsAhead>> = Mutex::new(None);

fn presents_ahead() -> std::sync::MutexGuard<'static, Option<PresentsAhead>> {
    PRESENTS_AHEAD.lock().unwrap_or_else(|e| e.into_inner())
}

/// A present sent ahead as submission `flown`, with `air` earlier ones not
/// finished, whose `Present` took `call`.
fn present_ahead(flown: u64, air: u64, call: std::time::Duration) {
    let mut p = presents_ahead();
    let p = p.get_or_insert_with(PresentsAhead::default);
    let us = call.as_micros() as u64;
    p.presents += 1;
    p.air = (p.air.0 + air, p.air.1.max(air));
    p.call = (p.call.0 + us, p.call.1.max(us));
    p.flying.push_back((flown, std::time::Instant::now()));
}

/// Submissions up to `last` have landed: the presents among them.
fn presents_landed(last: u64) {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    while let Some(&(flown, since)) = p.flying.front() {
        if flown > last {
            break;
        }
        p.flying.pop_front();
        let us = since.elapsed().as_micros() as u64;
        p.land = (p.land.0 + 1, p.land.1 + us, p.land.2.max(us));
    }
}

/// For the frame-rate line: [`PresentsAhead`].
fn presents_ahead_line() {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    if p.presents == 0 {
        return;
    }
    let n = p.presents as f64;
    tracing::debug!(
        "presents sent ahead: {} since the last line; earlier presents the card had not finished at each: {:.2} on \
         average, {} at most; the swap chain's Present call {:.2} ms on average, {:.1} ms the longest; from that call \
         to the present's flight landing {:.1} ms on average, {:.1} ms the longest ({} landed)",
        p.presents,
        p.air.0 as f64 / n,
        p.air.1,
        p.call.0 as f64 / n / 1000.0,
        p.call.1 as f64 / 1000.0,
        if p.land.0 == 0 { 0.0 } else { p.land.1 as f64 / p.land.0 as f64 / 1000.0 },
        p.land.2 as f64 / 1000.0,
        p.land.0,
    );
    (p.presents, p.air, p.call, p.land) = (0, (0, 0), (0, 0), (0, 0, 0));
}

/// For the frame-rate line: [`CARD_CLOCK_US`] per frame, `ms` being the
/// frame's time. Returns the card's busy share by this count, in percent.
fn card_clock_line(frames: f64, ms: f64) -> f64 {
    let [idle, behind, stood, both, graphics, compute] =
        CARD_CLOCK_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    let busy = if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 };
    tracing::debug!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms; both host queues had \
         something of ours to run, neither standing at a wait for the other, {both:.1} ms; standing at a wait for \
         the other queue: the graphics queue {graphics:.1} ms, the compute queue {compute:.1} ms",
        busy
    );
    busy
}

/// Of the preparing: title memory copies (microseconds, bytes), since the
/// last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of one run,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second list, for its prelude or its list
/// behind, made when it first needs one, [`HostList::prelude`]); and, in
/// diagnostics builds, the bytes the process's private memory grew by while
/// lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in one run, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in one run: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The process's private bytes (around the making of lists).
#[cfg(feature = "diagnostics")]
pub(crate) fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// The process's private memory that is in the PC's physical memory (the
/// performance panel's RAM row). The private bytes are not that on
/// Windows: they count every page committed, touched or not, and whatever
/// else the system charges to the process's commit. Windows reports the
/// private working set in the longer form of the counters
/// (`PROCESS_MEMORY_COUNTERS_EX2`, Windows 10 22H2 on); a system that
/// fills only the short form leaves the field 0, or refuses the longer
/// one, and the private bytes stand in: an older Windows, and Wine, whose
/// private bytes are the anonymous memory resident or swapped out, so the
/// same thing already.
pub(crate) fn private_resident() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    /// `PROCESS_MEMORY_COUNTERS_EX2`: `cb`, the page faults, six sizes
    /// (the working set's and the quotas'), `PagefileUsage`, its peak and
    /// `PrivateUsage`, `PrivateWorkingSetSize`, `SharedCommitUsage`.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        _page_faults: u32,
        _before: [usize; 6],
        pagefile: usize,
        _between: [usize; 2],
        private_working_set: usize,
        _shared_commit: u64,
    }
    let mut c = Counters { cb: size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: our own process; the structure begins as the short form does
    // and `cb` says its whole size, which is what the call may fill.
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if filled && c.private_working_set != 0 {
        return c.private_working_set as u64;
    }
    // The short form, which every system fills.
    c = Counters { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: as above; the short form is the structure's beginning, up
    // to the peak of `PagefileUsage`.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.pagefile as u64
}

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
static ON_FAILURE: OnceLock<fn(&str, u32) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report, with the
/// process exit code: the device-removed reason where there is one).
pub fn on_failure(report: fn(&str, u32) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// What the runtime prints with the diagnostics report, after the GPU side's
/// lines (`larp-hle`: the storage module's counts, the settings
/// manager's update), in the order they were added.
static ON_REPORT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Adds to what the runtime prints with each diagnostics report.
pub fn on_report(report: fn()) {
    ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).push(report);
}

/// Reports shared by every build, including input stats and opt-in trials.
static ON_EVERY_REPORT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Adds a callback for each report, in every build.
pub fn on_every_report(report: fn()) {
    let mut callbacks = ON_EVERY_REPORT.lock().unwrap_or_else(|e| e.into_inner());
    if !callbacks.iter().any(|&old| std::ptr::fn_addr_eq(old, report)) {
        callbacks.push(report);
    }
}

/// What each of the layer's threads that does a frame's work beside the
/// title's threads calls first (`larp-hle`'s placement: binds it where
/// the title's threads run).
static ON_FRAME_THREAD: OnceLock<fn()> = OnceLock::new();

/// Sets what each of the layer's frame threads calls first.
pub fn on_frame_thread(start: fn()) {
    let _ = ON_FRAME_THREAD.set(start);
}

/// Called first by each of the layer's frame threads: the relay, its
/// helper and the lander, the memory value watcher, the shadow refresh
/// workers, the texture thread, the frame pacer. The layer's other
/// threads (pipeline compiles, writers, watchers, the window) do not call
/// it.
pub(crate) fn frame_thread() {
    if let Some(start) = ON_FRAME_THREAD.get() {
        start();
    }
}

/// Close reports errors already encountered while recording. A failed
/// D3D12 command list cannot be reset: recovery requires recording a new
/// list from scratch, not calling Close again and masking the first HRESULT.
pub(crate) fn close_list(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    // SAFETY: the caller's recording command list.
    let result = unsafe { list.Close() };
    if result.as_ref().err().is_some_and(|e| crate::oom::is_oom_code(e.code().0)) {
        crate::oom::note_failure("closing a host command list", 0);
    }
    result
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`LARP_D3D12_DEBUG=1` names
/// the command, on a D3D12 that has the layer).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    // Several threads can find the device gone at once (a submission, a
    // copy, a view pass): the first reports, the rest wait for the process
    // to end rather than each appending a report of the same removal.
    static CLAIM: FailureClaim = FailureClaim::new();
    if !CLAIM.claim() {
        loop {
            std::thread::park_timeout(std::time::Duration::from_secs(60));
        }
    }
    let mut text = what.to_string();
    let mut removed = false;
    let mut reason = None;
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            removed = true;
            reason = Some(e.code().0 as u32);
            // The numeric code beside the message: the message is the
            // system's, in its language, and a reader (the launcher) that
            // looks for the code must find it whatever that language is.
            text.push_str(&format!("; device removed: {e} ({:#010x})", e.code().0 as u32));
            // A copy/upload/view thread can discover the removal before a
            // submitting thread does. Collect DRED here too, or that first
            // failure loses the fault address and command-list breadcrumbs.
            if dred_capture_on() && !has_dred_report(&text) {
                text.push_str(&host.removal_data(&[]));
            }
            log_removal_context();
            let stopped = std::mem::take(&mut *STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()));
            crate::shader_cache::learn_from_removal(&stopped);
            let stopped = std::mem::take(&mut *STOPPED_RECORDS_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()));
            crate::records_learned::learn_from_removal(&stopped);
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; no debug layer messages (LARP_D3D12_DEBUG=1, where the D3D12 has the layer; \
                 vkd3d-proton has none, and reports a fault in its own log with VKD3D_CONFIG=fault and \
                 VKD3D_DEBUG=err)",
            ),
            None => {}
        }
    }
    tracing::error!("{text}");
    // The card driver's dump of the fault, if Aftermath is on: written by
    // a thread of the driver's, which the end of the process would cut off.
    #[cfg(feature = "aftermath")]
    if removed {
        crate::aftermath::wait_dump();
    }
    // vkd3d-proton marks the device removed before it writes its fault
    // report (up to 5 s to see the loss, 1 s for the driver's report: its
    // `device.c`, `d3d12_device_report_fault`); ending the process at once
    // would cut the report off.
    if removed && let Some(config) = vkd3d_reports_faults() {
        tracing::error!("device removal: the process ends in 6 s, after vkd3d-proton's fault report (VKD3D_CONFIG={config})");
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
    report_and_exit(&text, failure_exit_code(reason))
}

/// A scheduling failure establishes neither device loss nor a GPU HRESULT.
/// Never re-enter a possibly stuck driver here to generate diagnostics.
pub(crate) fn fail_pipeline(what: std::fmt::Arguments) -> ! {
    static CLAIM: FailureClaim = FailureClaim::new();
    if !CLAIM.claim() {
        loop {
            std::thread::park();
        }
    }
    let text = what.to_string();
    tracing::error!("{text}");
    report_and_exit(&text, 1)
}

fn report_and_exit(text: &str, code: u32) -> ! {
    match ON_FAILURE.get() {
        Some(report) => report(text, code),
        None => std::process::abort(),
    }
}

/// The first caller wins: one report for one failure, however many
/// threads find it. Platform-free, so the claim is unit-tested without a
/// device.
struct FailureClaim(std::sync::atomic::AtomicBool);

impl FailureClaim {
    const fn new() -> FailureClaim {
        FailureClaim(std::sync::atomic::AtomicBool::new(false))
    }

    fn claim(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
}

/// The process exit code for a host GPU failure: the actual
/// `GetDeviceRemovedReason` HRESULT (device hung/reset and driver errors
/// are not device-removed), or device-removed where the failure came
/// without a removal reason.
fn failure_exit_code(reason: Option<u32>) -> u32 {
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    reason.filter(|&code| code != 0).unwrap_or(DXGI_ERROR_DEVICE_REMOVED)
}

/// Whether the failure text already includes a DRED report from a submission path.
fn has_dred_report(text: &str) -> bool {
    [
        "; page fault",
        "; breadcrumbs",
        "; no device-removed data",
        "; no breadcrumbs",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

#[cfg(test)]
#[test]
fn failure_text_detects_existing_dred_report() {
    for report in [
        "; page fault at 0x1234",
        "; breadcrumbs (done/count, list) []",
        "; no device-removed data from this D3D12",
        "; no breadcrumbs (0x887A0004)",
    ] {
        assert!(has_dred_report(report), "{report}");
    }
    assert!(!has_dred_report("host GPU device removed after a submission"));
}

#[cfg(test)]
#[test]
fn only_the_first_failure_claim_wins() {
    let claim = FailureClaim::new();
    let wins: Vec<bool> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(|| claim.claim())).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(wins.iter().filter(|&&w| w).count(), 1, "{wins:?}");
    assert!(!claim.claim());
}

#[cfg(test)]
#[test]
fn the_exit_code_is_the_removal_reason() {
    assert_eq!(failure_exit_code(Some(0x887A_0006)), 0x887A_0006, "device hung");
    assert_eq!(failure_exit_code(Some(0x887A_0007)), 0x887A_0007, "device reset");
    assert_eq!(failure_exit_code(None), 0x887A_0005);
    assert_eq!(failure_exit_code(Some(0)), 0x887A_0005);
}

#[cfg(test)]
#[test]
fn dred_capture_is_on_unless_turned_off() {
    use std::ffi::OsStr;
    assert!(dred_capture_setting(None), "the first crash has breadcrumbs");
    assert!(dred_capture_setting(Some(OsStr::new("1"))));
    assert!(!dred_capture_setting(Some(OsStr::new("0"))));
    assert!(!dred_capture_setting(Some(OsStr::new("off"))));
    assert!(!dred_capture_setting(Some(OsStr::new("OFF"))));
}

#[cfg(test)]
#[test]
fn stopped_program_takes_the_mesh_program_of_records() {
    // The markers of a player's three removals (11/12/2026): a batch's clamp or compute pass.
    for marker in [
        "no marker; under note 7 (command 36): indirect mesh [mesh 95a773fcf109943d, pixel 68954fce6cd4d34e] as records",
        "records compute: indirect mesh [mesh 95a773fcf109943d, pixel 68954fce6cd4d34e] as records",
        "mesh [mesh 95a773fcf109943d, pixel 68954fce6cd4d34e] as records",
    ] {
        assert_eq!(stopped_program(marker), Some(Stopped::Records(0x95a7_73fc_f109_943d)), "{marker}");
    }
    // A mesh pipeline run as records without a pixel stage still names its mesh program.
    assert_eq!(
        stopped_program("records clamp: indirect mesh [mesh 95a773fcf109943d] as records"),
        Some(Stopped::Records(0x95a7_73fc_f109_943d))
    );
    // A draw of any other pipeline: its pixel program, as before.
    assert_eq!(
        stopped_program("indirect [vertex 5d627391703fcb4c, pixel 4a399c417a239bc8]"),
        Some(Stopped::Pixel(0x4a39_9c41_7a23_9bc8))
    );
    assert_eq!(
        stopped_program("indirect mesh [mesh 94d3b7adff156e18, pixel 9adf19eb2bcb238a]"),
        Some(Stopped::Pixel(0x9adf_19eb_2bcb_238a))
    );
    // Nothing to learn: a dispatch, a copy of ours, a cut-short hash.
    assert_eq!(stopped_program("dispatch [compute 3e7c51f5a390d0f0]"), None);
    assert_eq!(stopped_program("no marker before it"), None);
    assert_eq!(stopped_program("indirect mesh [mesh 95a773fc] as records"), None);
}

/// `VKD3D_CONFIG`, if it asks vkd3d-proton for its fault report or its
/// breadcrumbs (`fault`, `breadcrumbs`, `breadcrumbs_sync`,
/// `breadcrumbs_trace`: whole names between commas or semicolons, as it
/// reads them).
fn vkd3d_reports_faults() -> Option<String> {
    let config = std::env::var("VKD3D_CONFIG").ok()?;
    config
        .split([',', ';'])
        .any(|o| o == "fault" || o == "breadcrumbs" || o == "breadcrumbs_sync" || o == "breadcrumbs_trace")
        .then_some(config)
}

/// Why there is no host device, in the words shown to the player
/// ([`unsupported_gpu_message`]), kept from the one attempt [`host`]
/// makes so every later caller can say the same thing.
static HOST_FAILURE: OnceLock<String> = OnceLock::new();

/// The host GPU, created on first use; `None` without one. A run must
/// not carry on without one: it used to (the title ran headless,
/// submitting command lists to nothing, until copyback stopped it
/// seconds in with no hint that the card was the problem — an RX 590
/// GME, pre-RDNA1, in the field). [`require_host_device`] is the gate
/// a run passes before the title starts; the `None` left here is for
/// the offline paths (the translator's pipelines) that can say so and
/// stop on their own.
pub(crate) fn host() -> Option<&'static Host> {
    static HOST: OnceLock<Option<Host>> = OnceLock::new();
    let host = HOST
        .get_or_init(|| match create() {
            Ok(host) => Some(host),
            Err(e) => {
                // `pick_host_device`'s error is already the player's
                // message; a later setup failure (a queue, a fence)
                // is a bare HRESULT and gets the same framing.
                let message = e.message();
                let why = if message.starts_with("LumeGX cannot start") {
                    message
                } else {
                    format!(
                        "LumeGX cannot start: the Direct3D 12 device could not be set up ({message}). \
                         Update your graphics driver and try again; if it keeps happening, send the \
                         logs (play.log) with a bug report."
                    )
                };
                tracing::error!("host device: {why}");
                let _ = HOST_FAILURE.set(why);
                None
            }
        })
        .as_ref();
    // Our heavy passes, made once the host exists, at the title's menu (`crate::ours`).
    static WARM: std::sync::Once = std::sync::Once::new();
    if host.is_some() && !WARM.is_completed() {
        WARM.call_once(crate::ours::warm);
    }
    host
}

/// Makes the host device now, or says why there is none in words for
/// the player ([`unsupported_gpu_message`]: the cards found, what each
/// lacks, what LumeGX needs). A run calls this before the title starts
/// and ends cleanly on `Err`, instead of running headless into a
/// copyback stop. On a supported card this is the same device, made
/// at the same first use the title would have made it, only earlier:
/// nothing about the supported path changes.
pub fn require_host_device() -> Result<(), String> {
    if host().is_some() {
        return Ok(());
    }
    Err(HOST_FAILURE.get().cloned().unwrap_or_else(|| unsupported_gpu_message(&[], None)))
}

fn create() -> windows::core::Result<Host> {
    // Before the device: vkd3d-proton reads its options when it is made.
    crate::pipeline::prepare_host();
    // And PIX's capture libraries hook its making.
    crate::pix::load();
    // And NVIDIA's Aftermath takes no device made before it was enabled.
    #[cfg(feature = "aftermath")]
    crate::aftermath::enable();
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer under its switch, in every build: a fault that
        // shows only at a release build's frame times is looked for there.
        let debug = std::env::var_os("LARP_D3D12_DEBUG").is_some();
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "D3D12 debug layer: not available (LARP_D3D12_DEBUG)"),
            }
            // GPU-based validation (`LARP_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if std::env::var_os("LARP_D3D12_GBV").is_some()
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::debug!("D3D12 debug layer: GPU-based validation on (LARP_D3D12_GBV)");
            }
        }
        // Device-removed data (the command that faulted, the faulting
        // address), read when the device is removed. The runtime's own
        // breadcrumbs and page-fault record are on for every run
        // (`dred_capture_on`), so the first removal is not blind; only
        // our per-command marker texts stay gated (`dred_on`).
        if dred_capture_on() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
            }
        }
        // The high-performance adapter with enhanced barriers (#852).
        let device = create_host_device()?;
        let luid = device.GetAdapterLuid();
        crate::overlay::gpu::adapter(luid.LowPart, luid.HighPart);
        #[cfg(feature = "aftermath")]
        crate::aftermath::initialize(&device);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        // What the host can do, asked once; the paths below read it.
        let caps = crate::caps::Caps::read(&device, adapter.as_ref());
        // The runtime's background work (the driver compiling shaders again
        // on the "D3D Background Thread"s, for minutes after pipelines were
        // made or loaded) is left as it is: while those threads ran, the
        // same shot took 1,000-1,200 ms a frame, and 830-950 ms from the
        // moment they stopped (one run), but whether
        // the card is slower with the shaders it then keeps is not known.
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        if let Some((narrowest, widest)) = caps.wave_lanes {
            tracing::info!(min = narrowest, max = widest, "host device: wave lanes");
            // The widest wave the card runs, unless `LARP_HOST_MAX_WAVE` (32 or 64, a width the
            // card supports) picks another: 32 on a card of 32 and 64 (AMD RDNA) translates with
            // the forms tested on NVIDIA. (A black picture on AMD was the view
            // heap's size, `descriptor::host::probe_view_limit`, not this.)
            let max = std::env::var("LARP_HOST_MAX_WAVE")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| n >= narrowest && n <= widest && n.is_power_of_two())
                .unwrap_or(widest);
            tracing::info!(lanes = max, "host device: shaders translated for waves of this many lanes");
            larp_shader::emit::set_host_max_wave(max);
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let compute: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: crate::queues::COMPUTE_TYPE,
            ..Default::default()
        })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let compute_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let copy_queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        let copy_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let tiles_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        // AMD (VendorId 0x1002): the AMD-only translation workarounds (BVH builder
        // atomic UAV fences, `larp_shader::emit::bvh_fences_enabled`); NVIDIA unaffected.
        let ids = caps.ids;
        let is_amd = caps.amd();
        larp_shader::emit::set_host_amd(is_amd);
        // Native 16-bit shader operations (`D3D12_OPTIONS4`, its third field).
        let native_half = caps.native_half;
        larp_shader::emit::set_host_native_half(native_half);
        tracing::info!(native_half, "host: native 16-bit shader operations");
        let (half_math, nearest, toward_zero) = crate::half_check::run(&device, &queue);
        if native_half && !half_math {
            // the card's half math flushes or rounds otherwise than the console: f32 math then
            larp_shader::emit::set_host_native_half(false);
        }
        larp_shader::emit::set_host_half_convert(nearest, toward_zero);
        tracing::info!(half_math, ?nearest, ?toward_zero, "host: the card's half math and conversions against the console's bits");
        // The RX 6000 workarounds (AMD RDNA 2 under Windows): by the card's generation, its PCI
        // device id (`crate::amdgen`), where the table knows it; else by what the driver lacks:
        // byte offset views (`D3D12_OPTIONS22.CreateByteOffsetViewsSupported`, see
        // `crate::byteviews`). An RX 9000 card with an old driver lacks them too (#80).
        let generation = caps.amd_generation;
        let byte_offset_views = caps.byte_offset_views;
        let rdna2 = is_amd && crate::amdgen::rdna2_workarounds(generation, byte_offset_views);
        larp_shader::emit::set_host_rdna2(rdna2);
        // RDNA 1 (RX 5000): pixel programs' non-uniform heap indices are read as one value for
        // the wave (`larp_shader::emit::ps_nonuniform_first_lane`): AMD's own waterfall loops
        // for them hung the GPU there (`docs/rx5700xt-records-hang.md`).
        let rdna1 = generation == Some(crate::amdgen::AmdGen::Rdna1);
        larp_shader::emit::set_host_rdna1(rdna1);
        if larp_shader::emit::ps_nonuniform_first_lane() {
            tracing::info!(
                rdna1,
                "host device: pixel programs' non-uniform heap indices are read as one value for the wave \
                 (LARP_PS_NONUNIFORM_FIRST_LANE; AMD RDNA 1 by default)"
            );
        }
        // Barycentrics in pixel shaders (none on AMD RDNA 1, the RX 5000 cards): without
        // them pixel programs that read the console's are translated to read inputs of ours,
        // which a geometry stage writes (`larp_shader::emit::barycentrics_gs`).
        let barycentrics = caps.barycentrics;
        larp_shader::emit::set_host_barycentrics(barycentrics);
        if !larp_shader::emit::host_barycentrics() {
            tracing::info!(
                supported = barycentrics,
                "host device: pixel programs that read barycentrics or one vertex's value get a geometry stage that writes them (no barycentrics on the host, or LARP_BARYCENTRICS=0)"
            );
        }
        // Inline ray queries (ray tracing tier 1.1; none on AMD RDNA 1): without them the
        // structure walks of the programs in the site table become misses
        // (`larp_shader::emit::host_ray_queries`), not queries the host refuses.
        let ray_queries = caps.ray_queries();
        larp_shader::emit::set_host_ray_queries(ray_queries);
        // The ray-tracing scene pass's `auto` can be decided from here on (`crate::scenepass`).
        crate::scenepass::host_known();
        if !larp_shader::emit::host_ray_queries() {
            tracing::info!(
                supported = ray_queries,
                "host device: the ray-query sites of the title's programs miss, and replacements that trace are not used (no ray tracing tier 1.1 on the host, or LARP_RAY_QUERIES=0): no ray-traced shadows, reflections or lighting"
            );
        }
        if is_amd {
            let driver = caps.driver.map(crate::amdgen::driver_version).unwrap_or_else(|| "unknown".to_owned());
            tracing::info!(
                card = %ids.map(|(v, d)| format!("{v:04x}:{d:04x}")).unwrap_or_default(),
                generation = generation.map_or("not in the table: by the driver", crate::amdgen::AmdGen::name),
                driver = %driver,
                byte_offset_views,
                bvh_fences = larp_shader::emit::bvh_fences_enabled(),
                rdna2,
                heap_first_lane = larp_shader::emit::heap_first_lane(),
                heap_nonuniform = ?larp_shader::emit::heap_nonuniform_programs()
                    .iter()
                    .map(|h| format!("{h:016x}"))
                    .collect::<Vec<_>>(),
                "host device: AMD GPU detected (AMD workarounds active; NVIDIA unaffected); RX 6000 workarounds (rdna2: an RDNA 2 card by its device id, a card the table does not know by no byte offset views): heap indices read as one value for the wave (LARP_HEAP_FIRST_LANE)"
            );
            if crate::amdgen::driver_too_old(generation, byte_offset_views) {
                tracing::warn!(
                    driver = %driver,
                    generation = generation.map_or("", crate::amdgen::AmdGen::name),
                    "host device: the AMD driver is older than those larp-amd is tested with (it offers no byte offset views on this card; Adrenalin 26.11 does): update it (AMD Software: Adrenalin Edition). The RX 6000 workarounds stay off on this card"
                );
            }
        }
        if let Some(programs) = larp_shader::emit::no_live_quads_key() {
            tracing::info!(
                programs,
                "shader translation: killed pixels leave at the kill, not with their quad (LARP_NO_LIVE_QUADS; 0 turns it off)"
            );
        }
        if larp_shader::emit::defer_pixel_discards() {
            tracing::info!(
                "shader translation: a pixel program's discard exits are made one exit (LARP_DEFER_DISCARDS)"
            );
        }
        let features = crate::caps::Features::choose(&caps);
        caps.say();
        features.say();
        say_features(&caps, native_half && half_math, rdna2);
        crate::heaps::settle(crate::cardmem::layer_budget(caps.local_budget));
        tracing::info!("host device: D3D12 device made");
        Ok(Host {
            device,
            queues: [queue, compute],
            fences: [fence, compute_fence],
            submitted: Mutex::new([0; 2]),
            signalled: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            waited: Mutex::new([0; 2]),
            ordered: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            sends_made: std::sync::atomic::AtomicBool::new(false),
            sends_at: std::sync::atomic::AtomicU64::new(0),
            copy_queue,
            copy_fence,
            copy_sent: std::sync::atomic::AtomicU64::new(0),
            copy_waited: Mutex::new([0; 2]),
            tiles_fence,
            tiles_sent: std::sync::atomic::AtomicU64::new(0),
            tiles_waited: std::sync::atomic::AtomicU64::new(0),
            event,
            rtv_size,
            messages,
            presenter: Mutex::new(None),
            adapter,
            caps,
            features,
        })
    }
}

/// Says the host-dependent features chosen elsewhere (by the translator's
/// switches and the record), in the block `crate::caps` starts.
fn say_features(caps: &crate::caps::Caps, native_half: bool, rdna2: bool) {
    use crate::caps::said;
    let has = |yes: bool, what: &str| if yes { format!("the host has {what}") } else { format!("the host has no {what}") };
    said("native 16-bit shader math", "", native_half, &has(caps.native_half, "native 16-bit operations, used where its half math is the console's"));
    said("barycentrics read by pixel programs", "LARP_BARYCENTRICS", larp_shader::emit::host_barycentrics(), &has(caps.barycentrics, "barycentrics"));
    said("inline ray queries", "LARP_RAY_QUERIES", larp_shader::emit::host_ray_queries(), &has(caps.ray_queries(), "ray tracing tier 1.1"));
    said("mesh shaders", "", caps.mesh_shaders(), &has(caps.mesh_shaders(), "mesh shaders at shader model 6.6"));
    said("depth bounds test", "", caps.depth_bounds, &has(caps.depth_bounds, "it"));
    said("RX 6000 workarounds", "", rdna2, if rdna2 { "an RDNA 2 card, or an AMD card the table does not know without byte offset views" } else { "not an RDNA 2 card" });
    said("heap indices read as one value for the wave", "LARP_HEAP_FIRST_LANE", larp_shader::emit::heap_first_lane(), "with the RX 6000 workarounds");
    said(
        "pixel programs' non-uniform heap indices read as one value for the wave",
        "LARP_PS_NONUNIFORM_FIRST_LANE",
        larp_shader::emit::ps_nonuniform_first_lane(),
        "on an RDNA 1 card",
    );
    said("structure builder fences", "LARP_BVH_FENCES", larp_shader::emit::bvh_fences_enabled(), "on an AMD card");
    let threads = crate::threadpol::policy_name();
    said("frame threads' priorities by role", "LARP_FRAME_THREADS", threads != "off", &threads);
}

/// Selects the first high-performance hardware D3D12 adapter that supports
/// enhanced barriers (`#852`), so hybrid-GPU laptops do not stall on an iGPU
/// that lacks `D3D12_OPTIONS12.EnhancedBarriersSupported`. Falls back to the
/// default adapter if `IDXGIFactory6` enumeration yields none.
unsafe fn create_host_device() -> windows::core::Result<ID3D12Device> {
    unsafe { pick_host_device() }.map(|(device, _)| device)
}

/// The card a run uses (`larp adapter`).
#[derive(Clone, Debug)]
pub struct HostAdapter {
    pub name: String,
    pub memory_mb: u64,
    /// Its PCI vendor.
    pub vendor: u32,
}

/// The card [`create_host_device`] picks, by making the device as a run does.
pub fn host_adapter() -> windows::core::Result<HostAdapter> {
    // SAFETY: makes a device and lets it go.
    unsafe { pick_host_device() }?.1.ok_or_else(windows::core::Error::empty)
}

/// A card [`pick_host_device`] passed over, and why: what the
/// unsupported-GPU message names, so the player is told which card
/// was found and what it lacks instead of meeting a headless run.
#[derive(Clone, Debug)]
struct RejectedAdapter {
    name: String,
    vendor: u32,
    device: u32,
    vram_mb: u64,
    why: String,
}

/// What the player is told when no card can be the host device: the
/// cards found and what each lacks, what LumeGX needs, and what to
/// do. RDNA 1 (RX 5000) is supported and said so; a pre-RDNA1 AMD
/// card (GCN/Polaris, RX 400/500) has no enhanced barriers in any
/// driver, and the message says no setting changes that, so the
/// player does not retry into the same wall (the field RX 590 GME
/// run did, twice). A rejected card of a supported generation is
/// most likely its driver, and is told that instead.
fn unsupported_gpu_message(rejected: &[RejectedAdapter], fallback: Option<&str>) -> String {
    let mut text = String::from("LumeGX cannot start: no usable Direct3D 12 graphics card was found.\n\nDetected:");
    if rejected.is_empty() {
        text.push_str("\n- no hardware Direct3D 12 adapter could be opened");
        if let Some(why) = fallback {
            text.push_str(&format!(" ({why})"));
        }
    }
    for card in rejected {
        text.push_str(&format!("\n- {} ({:04x}:{:04x}, {} MiB): {}", card.name, card.vendor, card.device, card.vram_mb, card.why));
    }
    text.push_str(
        "\n\nLumeGX needs a Direct3D 12 graphics card (feature level 12_0) with D3D12 enhanced \
         barriers (ID3D12Device10 / ID3D12GraphicsCommandList7). On AMD that means RDNA 1 or \
         newer: Radeon RX 5000 series (RX 5500/5600/5700) and later are supported. Older AMD \
         GCN/Polaris cards (RX 400/500 series, including the RX 590) do not have enhanced \
         barriers and cannot run LumeGX; no setting changes that.",
    );
    // A card whose generation is supported (an RDNA 1+ AMD card by its
    // device id, `crate::amdgen`) was refused by its driver, not by
    // its hardware: say so, so an RX 5700 XT on an old driver is not
    // told to buy a new card.
    let supported_generation = rejected.iter().any(|c| c.vendor == 0x1002 && crate::amdgen::generation(c.device).is_some());
    if supported_generation {
        text.push_str(
            "\n\nOne of the cards above is of a supported generation, so this is most likely its \
             driver: update it (AMD Software: Adrenalin Edition) and try again.",
        );
    }
    text.push_str(
        "\n\nWhat to try: update your graphics driver; on a laptop with two graphics cards, make \
         sure the discrete card is enabled and selected for LumeGX; otherwise use a supported \
         graphics card.",
    );
    text
}

#[cfg(test)]
mod unsupported_gpu_tests {
    use super::{RejectedAdapter, unsupported_gpu_message};

    fn card(name: &str, vendor: u32, device: u32, why: &str) -> RejectedAdapter {
        RejectedAdapter { name: name.into(), vendor, device, vram_mb: 8192, why: why.into() }
    }

    #[test]
    fn a_pre_rdna1_card_is_named_and_told_it_cannot_run() {
        // The field case: RX 590 GME (Polaris), no enhanced barriers.
        let text = unsupported_gpu_message(&[card("Radeon RX 590 GME", 0x1002, 0x67df, "the host device has no D3D12 enhanced barriers")], None);
        assert!(text.contains("Radeon RX 590 GME (1002:67df, 8192 MiB)"), "{text}");
        assert!(text.contains("RX 5000 series (RX 5500/5600/5700) and later are supported"), "{text}");
        assert!(text.contains("including the RX 590"), "{text}");
        assert!(text.contains("no setting changes that"), "{text}");
        assert!(!text.contains("supported generation"), "{text}");
    }

    #[test]
    fn a_supported_generation_refused_by_its_driver_is_told_so() {
        // An RX 5700 XT (Navi 10, 0x731f) the driver would not open:
        // RDNA 1 is supported, so the advice is the driver.
        let text = unsupported_gpu_message(&[card("Radeon RX 5700 XT", 0x1002, 0x731f, "D3D12CreateDevice failed")], None);
        assert!(text.contains("supported generation"), "{text}");
        assert!(text.contains("update it (AMD Software: Adrenalin Edition)"), "{text}");
    }

    #[test]
    fn every_rejected_card_is_listed_and_none_at_all_still_says_what_is_needed() {
        let text = unsupported_gpu_message(
            &[
                card("Intel UHD Graphics", 0x8086, 0x9a49, "no enhanced barriers"),
                card("Radeon RX 580", 0x1002, 0x67df, "no enhanced barriers"),
            ],
            None,
        );
        assert!(text.contains("Intel UHD Graphics"), "{text}");
        assert!(text.contains("Radeon RX 580"), "{text}");
        let none = unsupported_gpu_message(&[], Some("0x887A0004"));
        assert!(none.contains("no hardware Direct3D 12 adapter could be opened (0x887A0004)"), "{none}");
        assert!(none.contains("enhanced barriers"), "{none}");
    }
}

/// The device, and its card where the enumeration named it (not for the default adapter).
/// With no usable card the error is the player's message
/// ([`unsupported_gpu_message`]), not a bare HRESULT.
unsafe fn pick_host_device() -> windows::core::Result<(ID3D12Device, Option<HostAdapter>)> {
    // Before any D3D12 device: the request removes devices made before it.
    crate::uploadheaps::opt_in();
    let mut rejected: Vec<RejectedAdapter> = Vec::new();
    if let Ok(factory) = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) } {
        let mut idx = 0u32;
        while let Ok(adapter) = unsafe {
            factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        } {
            idx += 1;
            let desc = unsafe { adapter.GetDesc1() }.ok();
            let name = desc
                .as_ref()
                .map(|d| {
                    let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                    String::from_utf16_lossy(&d.Description[..end])
                })
                .unwrap_or_else(|| format!("adapter #{idx}"));
            let vendor = desc.as_ref().map_or(0, |d| d.VendorId);
            let device = desc.as_ref().map_or(0, |d| d.DeviceId);
            let vram_mb = desc.as_ref().map_or(0, |d| d.DedicatedVideoMemory >> 20);
            if let Some(ref d) = desc
                && (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0
            {
                rejected.push(RejectedAdapter { name, vendor, device, vram_mb: vram_mb as u64, why: "a software adapter, not a graphics card".into() });
                continue;
            }
            let mut candidate: Option<ID3D12Device> = None;
            let created = unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut candidate) }
                .and_then(|()| candidate.ok_or_else(windows::core::Error::empty));
            match created {
                Ok(dev) => match enhanced_barriers(&dev) {
                    Ok(()) => {
                        tracing::info!(
                            adapter = %name,
                            vendor = format_args!("{vendor:#06x}"),
                            vram_mb,
                            "host device: selected high-performance adapter"
                        );
                        return Ok((dev, Some(HostAdapter { name, memory_mb: vram_mb as u64, vendor })));
                    }
                    Err(e) => {
                        tracing::info!(
                            adapter = %name,
                            vendor = format_args!("{vendor:#06x}"),
                            vram_mb,
                            error = %e,
                            "host device: skipping adapter without enhanced barriers"
                        );
                        rejected.push(RejectedAdapter { name, vendor, device, vram_mb: vram_mb as u64, why: e.message() });
                    }
                },
                Err(e) => {
                    tracing::info!(
                        adapter = %name,
                        vendor = format_args!("{vendor:#06x}"),
                        vram_mb,
                        error = %e,
                        "host device: skipping adapter (D3D12CreateDevice failed)"
                    );
                    rejected.push(RejectedAdapter {
                        name,
                        vendor,
                        device,
                        vram_mb: vram_mb as u64,
                        why: format!("Direct3D 12 at feature level 12_0 could not be opened on it ({})", e.message()),
                    });
                }
            }
        }
    }
    // The default adapter, where the enumeration named none usable:
    // on a hybrid laptop that can still be the discrete card.
    let mut device: Option<ID3D12Device> = None;
    let fallback = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
        .and_then(|()| device.ok_or_else(windows::core::Error::empty))
        .and_then(|device| enhanced_barriers(&device).map(|()| device));
    match fallback {
        Ok(device) => Ok((device, None)),
        Err(e) => Err(windows::core::Error::new(DXGI_ERROR_UNSUPPORTED, unsupported_gpu_message(&rejected, Some(&e.message())))),
    }
}

/// What the host device must have for the layer's barriers: D3D12 enhanced
/// barriers (`D3D12_OPTIONS12.EnhancedBarriersSupported`), and its lists as
/// `ID3D12GraphicsCommandList7`, whose `Barrier` records them. The title's
/// barrier groups and the layer's own waits go to the host as enhanced
/// barriers (`crate::barriers`), and a title texture's host texture is
/// made in the layout the title names, which `ID3D12Device10` takes. The
/// error names the missing one; a device without it is no host device.
fn enhanced_barriers(device: &ID3D12Device) -> windows::core::Result<()> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        return Err(windows::core::Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which \
             the layer requires",
        ));
    }
    device.cast::<ID3D12Device10>().map_err(|e| {
        windows::core::Error::new(
            e.code(),
            "the host device is no ID3D12Device10 (D3D12 enhanced barriers: a texture made in a layout), which the \
             layer requires",
        )
    })?;
    crate::allocators::closed_list(crate::allocators::DIRECT, device)?
        .cast::<ID3D12GraphicsCommandList7>()
        .map(drop)
        .map_err(|e| {
            windows::core::Error::new(
                e.code(),
                "the host device's command lists are no ID3D12GraphicsCommandList7 (D3D12 enhanced barriers), \
                 which the layer requires",
            )
        })
}

/// Places of a list's `held_lately`.
const HELD_LATELY: usize = 8;

/// A host command list, recorded from allocators of the threads that open
/// it (`crate::allocators`).
pub(crate) struct HostList {
    /// The host's list: recorded into through [`HostList::list`], named and sent as
    /// [`HostList::object`].
    raw: ID3D12GraphicsCommandList,
    /// The same list as `ID3D12GraphicsCommandList7`, for its `Barrier`
    /// (`crate::barriers`): cast once when the list is made. Through [`HostList::list7`].
    raw7: ID3D12GraphicsCommandList7,
    /// No host command was recorded since the list's reset ([`HostList::list`] was not asked
    /// for).
    unused: std::sync::atomic::AtomicBool,
    /// `LARP_LIST_OPEN_LATE`: the reset left the host list closed, on no allocator; its first
    /// host command opens it ([`HostList::first_command`]).
    unopened: std::sync::atomic::AtomicBool,
    /// Its draws, dispatches and drops not yet in the totals.
    pub(crate) counts: crate::drawcount::Counts,
    /// Release diagnostics counters recorded on this list (PR-1):
    /// plain local adds, settled at close like `counts`.
    pub(crate) diag: larp_core::diag::Local,
    /// Work for submission time, in recorded order.
    deferred: Mutex<Deferred>,
    /// Copies the list holds (`Deferred::copies_held`), each at the place
    /// its address falls on, 0 for none: [`HostList::hold_copy`] of one of
    /// them returns with no lock. Written with `deferred` locked, and
    /// emptied with it ([`HostList::clear`]), so a copy found here is held.
    held_lately: [std::sync::atomic::AtomicUsize; HELD_LATELY],
    /// Objects [`HostList::keep`] has kept for the list (`Deferred::kept_ids`), by pointer, in
    /// front of its lock (`crate::bindhead`). Written with `deferred` locked after the object is
    /// in the set, and emptied with it ([`HostList::clear`]).
    kept_seen: crate::bindhead::Seen,
    /// The pipelines [`HostList::used_pipeline_by`] has put in `pipelines`, by pointer, in front
    /// of its lock and its names' hashing. Emptied with `pipelines` ([`HostList::clear`]).
    pipelines_seen: crate::bindhead::Seen,
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    scratch: Mutex<Scratch>,
    /// The pages of published tables' lists the list's draws read (`crate::tabledirect`),
    /// held until its submissions finished or it is reset ([`HostList::clear`]).
    pub(crate) table_holds: crate::tabledirect::Holds,
    /// The title textures the list names, by host copy: by a use of a
    /// command of the title's ([`HostList::uses`]) or by a barrier of the
    /// title's ([`HostList::stated`]). The list moves none of them itself
    /// (`crate::barriers`): what it reads and writes is for the order
    /// between the host queues ([`Touch`]). Holding the copies keeps every
    /// texture the list names alive until it is reset, even if the title
    /// releases the resource first.
    named: Mutex<FastMap<usize, Named>>,
    /// The layouts the list's title barriers leave their textures in, in
    /// recorded order: host copy, subresource range, host layout. Applied
    /// to the textures when the list is submitted
    /// ([`HostList::layouts_submitted`]).
    entries: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, [u32; 6], u32)>>,
    /// The textures of the layer's own that the list has out of their
    /// resting state now, each with the state it is in
    /// ([`HostList::own_use`]): back there before the list closes.
    away: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, u32)>>,
    /// True when `away` may be non-empty, so `own_back` skips locking `away`
    /// on lists that never moved an owned texture.
    has_away: std::sync::atomic::AtomicBool,
    /// True after a buffer/global barrier was recorded on the list, so
    /// [`HostList::skippable_after_steps`] does not skip submitting a list that
    /// carries barriers.
    has_barrier: std::sync::atomic::AtomicBool,
    /// True for title-owned command lists created by `crate::list`; false for
    /// internal layer lists (`present`, `rt`, `capture`, `passrec`), which
    /// record commands directly onto the host list without touching `deferred`.
    title: bool,
    /// True after the list has been opened for recording and not yet cleared
    /// by `clear()`, so `reset()` skips a redundant second `clear()` on lists
    /// already cleared in `release()`.
    dirty: std::sync::atomic::AtomicBool,
    /// The twins of depth textures the list's commands name
    /// ([`HostList::holds_twin`]), by twin.
    twins: Mutex<FastMap<usize, std::sync::Arc<crate::resource::Twin>>>,
    /// Depth textures whose twins hold what the textures do at this point
    /// of the list (`LARP_TWIN_KEEP`, [`TwinKept`]); `has_twin_kept`: any.
    twin_kept: Mutex<Vec<TwinKept>>,
    has_twin_kept: std::sync::atomic::AtomicBool,
    /// Copies of colour twins back into their depth textures left for
    /// later (`LARP_TWIN_LATE`, [`LateBack`]); `has_late`: any.
    late: Mutex<Vec<LateBack>>,
    has_late: std::sync::atomic::AtomicBool,
    /// The pass that draws a depth plane's twin into the plane was
    /// recorded and left the list with its own heap, graphics root
    /// signature, pipeline, target, viewport, scissor and topology
    /// ([`HostList::pass_state_left`]).
    pass_state: std::sync::atomic::AtomicBool,
    /// An alias pool clear of ours (`crate::barriers`, `LARP_ALIAS_CLEAR_UAV`)
    /// set a descriptor heap of its own on the list
    /// ([`HostList::note_heaps_left`]).
    heaps_state: std::sync::atomic::AtomicBool,
    /// How often the last use of a texture the list names changed
    /// ([`HostList::uses_key`]), and how often to one that writes it
    /// ([`HostList::texture_writes`]).
    uses_changed: std::sync::atomic::AtomicU64,
    texture_writes: std::sync::atomic::AtomicU64,
    /// The list that runs just before this one with the fills done on the
    /// card ([`fill_late`]), made when the list first has such fills:
    /// most lists never have one.
    prelude: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// For `crate::copyback`: the list that runs behind the submission
    /// this list ends, copying the textures read through readback buffers
    /// that it wrote, made when it is first needed.
    behind: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// `LARP_TWIN_LATE`: the list that runs just before this one with the
    /// copies of twins into depth textures that this list is the first to
    /// need ([`HostList::late_before`]), made when first needed.
    late_side: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// The leases of the allocators the list, its prelude, its list
    /// behind and its late copies were last recorded from ([`LEASE_LIST`],
    /// [`LEASE_PRELUDE`], [`LEASE_BEHIND`], [`LEASE_LATE`]), held until
    /// that recording is done with: the list is opened again, given back
    /// ([`HostList::release`]) or dropped. The list's is `None` once given
    /// back: it holds nothing to run then.
    leases: Mutex<[Option<crate::allocators::Lease>; 4]>,
    /// The pipelines the list binds, for reports of slow submissions.
    pipelines: Mutex<std::collections::BTreeSet<String>>,
    /// The work its indirect executions may still do (`indirect`): a
    /// shader-writable word, zeroed when the list is submitted, and after
    /// it what the clamp notes about mesh records. In memory the CPU maps.
    budget: crate::oom::OnceRetry<(ID3D12Resource, usize)>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    card_budget: crate::oom::OnceRetry<ID3D12Resource>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// A device-local buffer constant buffer views of the list read, filled by copies on the card ([`HostList::card_constants`]):
    /// the buffer, the bytes used, and whether it is in the constant buffer
    /// state (it decays to the common state when a submission has run).
    card_constants: Mutex<Option<(ID3D12Resource, u64, bool)>>,
    /// What those copies read: the host copy (its pointer) and the title
    /// addresses (from, to), for the order between the host queues
    /// ([`Touch`]).
    card_reads: Mutex<Vec<(usize, usize, usize)>>,
    /// What the title's list holds that this host list does not show, as
    /// [`Repeat`] bits; set when a submission takes it ([`HostList::mark`]).
    repeat: std::sync::atomic::AtomicU8,
    /// The hudless copy this list recorded (`crate::hudless`), taken at its submission.
    hudless: std::sync::atomic::AtomicU64,
    /// With [`fill_late`]: fills of this submission done on the card, in its
    /// prelude: the scratch chunk and the offset in it, the host copy and
    /// the offset in its buffer, the bytes.
    card_fills: Mutex<Vec<(ID3D12Resource, u64, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>>,
    /// With [`copy_late`]: the ranges of host copies this submission's
    /// card copies write (copy, address, bytes), declared as shaders'
    /// writes are (`Step::GpuWrite`) so that the flight's landing puts
    /// them into title memory. Set anew at each submission of the list.
    card_declared: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>>,
    /// With [`refresh_late`]: the ranges of host copies this submission's
    /// card copies write from another copy (copy, address, bytes, the
    /// other copy), kept closed until the flight lands ([`Closed`]). Set
    /// anew at each submission of the list.
    card_closed: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// The list's number ([`fresh_id`]), taken anew at every reset: two
    /// equal ones are the same list with no reset between.
    id: std::sync::atomic::AtomicU64,
    pub(crate) delivery: crate::submitgap::Stamp,
    /// Moved wherever `Deferred::refreshed` is emptied while the list
    /// records: with [`HostList::id`], [`HostList::refresh_key`].
    refresh_epoch: std::sync::atomic::AtomicU64,
    /// Counts the list in [`ALIVE`] while it lives.
    _alive: Counted,
    /// The title's occlusion queries recorded into it (`crate::query`).
    queries: crate::query::OnList,
    /// Its timestamps of the card's clock, for the profiler's zones
    /// (`crate::cardzones`).
    pub(crate) zones: crate::cardzones::OnList,
    /// The texts of the markers `note_op` and `note_program` set, in order
    /// (for device-removed data without marker texts), with the host GPU
    /// range a copy reads.
    notes: Mutex<Vec<Note>>,
    /// With `LARP_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    /// What `crate::barriers` keeps of the list's draws and barrier calls
    /// (`crate::barriers::Marks`).
    #[cfg(feature = "diagnostics")]
    barrier_marks: Mutex<crate::barriers::Marks>,
}

/// An allocator and a closed list of their own (the card copies' lists,
/// [`Host::own_pair`]).
type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// The places in [`HostList::leases`].
const LEASE_LIST: usize = 0;
const LEASE_PRELUDE: usize = 1;
const LEASE_BEHIND: usize = 2;
const LEASE_LATE: usize = 3;

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
pub(crate) const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads.
type Note = (String, Option<(u64, u64)>);

/// With device-removed data on: the notes of each list closed and not cleared since, by the
/// host list. The list the card stopped in may be one of a submission still in flight, not
/// one of those that saw the removal (or of none: a list that did not close), and the
/// report pairs its markers with these: run C on an RX 5700 XT stopped in such a list, and
/// the report named its commands without their texts.
static CLOSED_NOTES: Mutex<Option<std::collections::HashMap<usize, Vec<Note>>>> = Mutex::new(None);

/// [`CLOSED_NOTES`]'s notes of the host list `list`.
fn closed_notes(list: usize) -> Option<Vec<Note>> {
    CLOSED_NOTES.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&list).cloned()
}

/// What a title list submitted holds beside its host list
/// (`crate::list`'s `taking`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Repeat {
    /// The title recorded a wait for earlier work (pipeline sync 0x420)
    /// into it: the title's setup lists, run before a list that reuses a
    /// transient page another queue, or this one earlier in the frame,
    /// released. Its submission goes behind everything submitted before it
    /// on both host queues.
    pub(crate) syncs: bool,
    /// It is submitted again with no reset since its last submission: its
    /// host list is one given back, which is not run, and the wait is
    /// recorded anew.
    pub(crate) again: bool,
    /// And its first submission did work besides its syncs, which is not
    /// run again.
    pub(crate) worked: bool,
}

/// What a list does with a title texture ([`HostList::named`]).
struct Named {
    /// Held until the list is reset.
    _copy: std::sync::Arc<crate::resource::HostTexture>,
    /// The list's last use of it ([`HostList::uses`]): the legacy state
    /// of a use that writes it, [`TEXTURE_READ`] for any that reads it, 0
    /// with none yet; and the states of the uses since that last changed,
    /// together.
    last: u32,
    seen: u32,
    /// A command of the list writes it, or a barrier of the title's in the
    /// list takes it to a layout the title writes it in.
    write: bool,
    /// The list's first naming of it is a barrier entry of the whole
    /// texture that ends what it holds: from or to UNDEFINED, or with the
    /// discard flag ([`HostList::stated`]). What the commands before wrote
    /// to it is read by nothing after.
    discarded_first: bool,
}

impl Named {
    fn of(copy: &std::sync::Arc<crate::resource::HostTexture>) -> Named {
        Named { _copy: copy.clone(), last: 0, seen: 0, write: false, discarded_first: false }
    }
}

/// A depth texture whose twins hold what it does at this point of a list's
/// recording (`LARP_TWIN_KEEP`): a copy between the two found them so in
/// the list, and nothing the list recorded since wrote the texture.
/// Shaders write a twin only between the title's barriers into unordered
/// access and out of it, so a copy into the twin at the next barrier in
/// is not needed, nor a copy back of a twin the commands between those
/// barriers did not write.
struct TwinKept {
    /// The depth texture's host copy and its twins, by pointer.
    depth: usize,
    twin: usize,
    /// The twins that hold what the texture does: [`TWIN_COLOUR`] (the
    /// colour twin: of a stencil plane, or of the one plane) and
    /// [`TWIN_PLANE`] (of the depth plane of a texture with a stencil plane).
    held: u8,
    /// Since then: the twins the commands' unordered views of the texture
    /// name, and the uses of the texture as unordered access in all and
    /// of those, told by the view ([`HostList::twin_wrote`]); a use that
    /// was not told counts as writing both.
    wrote: u8,
    uses: u32,
    told: u32,
}

impl TwinKept {
    /// The twins the commands may have written since the twins were held.
    fn written(&self) -> u8 {
        if self.uses != self.told { TWIN_COLOUR | TWIN_PLANE } else { self.wrote }
    }
}

const TWIN_COLOUR: u8 = 1;
const TWIN_PLANE: u8 = 2;

/// `LARP_TWIN_LATE`: a copy of a colour twin back into its depth texture
/// (one plane, whole, by `CopyResource`) that the list left out where the
/// title's entry took the texture out of unordered access
/// ([`HostList::twin_late`]). It is made before the first later command
/// that names the texture, in this list ([`HostList::late_named`]) or,
/// once the list is submitted, in a list of the layer's ahead of the
/// first list submitted after it that names the texture
/// ([`HostList::late_before`]); it is never made if that first naming
/// ends what the texture holds (an entry of the whole texture from or to
/// UNDEFINED, or with the discard flag).
///
/// Why that is enough: shaders write a twin only through unordered views
/// of its depth texture, in a layout the title's barriers name the texture
/// into; the texture is read only by commands that name it (a depth bind,
/// a copy, a view bound for a draw, `HostList::uses`) or in a layout a
/// barrier of the title's names it into (`HostList::stated`). A texture
/// that shares memory in the title's alias pool with another is put back to
/// UNDEFINED by the barrier that takes the other into use
/// (`crate::poolheap`), which names it. Depth textures have no readback
/// buffer (`crate::copyback::buffers::texture_buffer`).
struct LateBack {
    depth: std::sync::Arc<crate::resource::HostTexture>,
    twin: std::sync::Arc<crate::resource::Twin>,
    /// The host layout the title's entry left the texture in.
    layout: u32,
}

/// The [`LateBack`] copies of the lists submitted that no list submitted since
/// named the texture of, with the host queue of the list that left each
/// out. Taken under the submission lock (`Host::submit`).
static LATE_PENDING: Mutex<Vec<(LateBack, usize)>> = Mutex::new(Vec::new());
/// True when [`LATE_PENDING`] may be non-empty.
static LATE_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a submitted list's first naming of a depth texture with a
/// pending [`LateBack`] copy does with it: the copy is made ahead of the list,
/// left out (the naming ends what the texture holds), or neither (the
/// list does not name it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LateFate {
    Make,
    LeaveOut,
    Keep,
}

/// [`LateFate`] of a pending copy left out on host queue `from`, for a list
/// on queue `queue` whose first naming of the texture is `first` (`None`:
/// no naming; `Some(true)`: one that ends what it holds). The copy is left
/// out only on the queue that left it out: the order between the queues is
/// the title's fences', which a submission does not show.
fn late_fate(first: Option<bool>, from: usize, queue: usize) -> LateFate {
    match first {
        None => LateFate::Keep,
        Some(true) if from == queue => LateFate::LeaveOut,
        Some(_) => LateFate::Make,
    }
}

#[cfg(test)]
#[test]
fn late_copies_wait_for_their_first_reader() {
    // Not named: still pending.
    assert_eq!(late_fate(None, 0, 0), LateFate::Keep);
    assert_eq!(late_fate(None, 0, 1), LateFate::Keep);
    // Named first by an entry that ends what it holds, on the same queue.
    assert_eq!(late_fate(Some(true), 0, 0), LateFate::LeaveOut);
    // Named first by anything else, or from the other queue: made.
    assert_eq!(late_fate(Some(false), 0, 0), LateFate::Make);
    assert_eq!(late_fate(Some(true), 0, 1), LateFate::Make);
    assert_eq!(late_fate(Some(false), 1, 0), LateFate::Make);
}

#[cfg(test)]
#[test]
fn twin_kept_written() {
    let mut k = TwinKept { depth: 1, twin: 2, held: TWIN_COLOUR | TWIN_PLANE, wrote: 0, uses: 0, told: 0 };
    assert_eq!(k.written(), 0);
    // A use told by its view: the twin it names.
    (k.uses, k.told, k.wrote) = (1, 1, TWIN_COLOUR);
    assert_eq!(k.written(), TWIN_COLOUR);
    // A use no view told of: both.
    k.uses = 2;
    assert_eq!(k.written(), TWIN_COLOUR | TWIN_PLANE);
}

/// The host states in which a texture is written (target, unordered
/// access, depth write, stream out, copy and resolve destination, video
/// writes, ray-tracing structure): a list whose uses of a texture have
/// none of them only reads it.
const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000 | 0x2_0000 | 0x8_0000 | 0x40_0000 | 0x80_0000;

/// The pass that draws the twin of a depth plane into the plane: one
/// triangle over each mip of each slice, its pixel shader writing the
/// twin's texel as the depth, with the depth test "always" and no stencil
/// (the stencil plane is copied through a buffer and not touched here).
///
/// A 16-bit twin holds whole steps of 1/65535, and the depth written is
/// the step times the float nearest 1/65535 (0x37800080). That is how
/// The title's tiled lighting computes the depth of the
/// rectangles it then draws with the test "equal", one class of materials
/// a draw (all six of its vertex shaders multiply the class number by that
/// constant), so the pass and the draw give the host the same float, and
/// the host turns the same float into the same 24 bits. The step divided
/// by 65535 is another float for 512 of the 65,536 steps (none under 257),
/// and lands in another 24-bit step for 127 of them (none under 385).
pub(crate) const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
pub(crate) const PLANE_STEPS: &str = r#"
Texture2DArray<uint> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
pub(crate) const PLANE_FLOATS: &str = r#"
Texture2DArray<float> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

/// Views of twins the pass reads, in heaps of ours of this many views
/// each, made as the slots leased at once need them (`plane_views`): a
/// view must last until its list has run, so a slot still leased is
/// never handed out again.
const PLANE_VIEWS: u32 = plane_views::CHUNK;

mod plane_views;

/// What the pass draws with: the heaps of its views of twins, and per kind
/// of twin (16-bit steps or floats) and depth format the root signature
/// and pipeline, made when first needed (`None`: the host refused).
struct PlanePass {
    /// The heaps, in slot order: heap `s / PLANE_VIEWS` holds slot `s`.
    /// Made as slots are first leased in them and kept for the run, so a
    /// heap a list still names is never freed or rewritten under it.
    heaps: Mutex<Vec<PlaneHeap>>,
    step: u32,
    /// Who has which view's slot (`plane_views`).
    slots: plane_views::Slots,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

/// One heap of the pass's views of twins.
struct PlaneHeap {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
}

/// The pass's root signature and pipeline for one kind of twin and one
/// depth format.
type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PlanePass {}
// SAFETY: as above.
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let pass = PlanePass {
            heaps: Mutex::default(),
            // SAFETY: a plain query of the live device.
            step: unsafe {
                host.device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            },
            slots: plane_views::Slots::default(),
            made: Mutex::default(),
        };
        // The first heap now, as before: without it there is no pass.
        pass.heap(0)?;
        Some(pass)
    })
    .as_ref()
}

/// Compiles function `entry` of `source` for `target` with the system's
/// compiler, as the indirect-argument clamp is (`crate::indirect`), or takes
/// the code an earlier run kept of it (`crate::ours`).
pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    crate::ours::code(source, entry, target, || compile_now(source, entry, target))
}

/// [`compile`] with the system's compiler, now.
fn compile_now(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("larp"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("shaders of ours: one did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    /// Heap `which` of the views, made if this is the first slot leased
    /// in it; its heap and the CPU and GPU handles of its start. `None`
    /// if the host refused it (the required pass reports the refusal rather
    /// than letting later work sample stale depth).
    fn heap(&self, which: u32) -> Option<(ID3D12DescriptorHeap, usize, u64)> {
        let mut heaps = self.heaps.lock().unwrap_or_else(|e| e.into_inner());
        while heaps.len() <= which as usize {
            let host = host()?;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            // SAFETY: plain heap creation and queries.
            let heap = unsafe {
                let views: ID3D12DescriptorHeap = host
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: PLANE_VIEWS,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?;
                PlaneHeap {
                    cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                    gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                    views,
                }
            };
            heaps.push(heap);
        }
        let heap = &heaps[which as usize];
        Some((heap.views.clone(), heap.cpu, heap.gpu))
    }

    /// A slot for one view, with its heap and the CPU and GPU handles of
    /// the slot in it. The lease is the caller's to hold with the list.
    fn lease(&self) -> Option<(plane_views::Lease, ID3D12DescriptorHeap, usize, u64)> {
        let lease = self.slots.take();
        let (views, cpu, gpu) = self.heap(lease.slot() / PLANE_VIEWS)?;
        let place = ((lease.slot() % PLANE_VIEWS) * self.step) as usize;
        Some((lease, views, cpu + place, gpu + place as u64))
    }

    /// The root signature and pipeline for a twin of 16-bit steps (`steps`)
    /// or of floats and the depth format `format`.
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "depth planes: no pipeline to draw one from its twin; such planes stay as they are"
                );
                None
            }
        };
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        // SAFETY: `range` lives through serialization inside
        // `root_signature_from_params`; the PSO points at live data.
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            };
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let root = root_signature_from_params(device, &[param])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                // Every texel is written; stencil stays off.
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

/// Records into `list` the pass that draws `plane`, the twin of the depth
/// plane of `depth`, into that plane: `depth` in the depth-write state,
/// `plane` readable by pixel shaders. The pass sets the list's descriptor
/// heap, graphics root signature, pipeline, depth target, viewport,
/// scissor and topology and puts none of them back: the list records
/// nothing of the title's after it, or has the title's state set again
/// (`HostList::pass_state_left`).
fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    holder: &HostList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    // SAFETY: live resources.
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    // An R16 typeless twin (53) holds steps, read as R16_UINT (57); an R32
    // typeless one floats, read as R32_FLOAT (41). The depth view names
    // the depth-stencil format of the texture's family (44: 45, 19: 20).
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    // Each view's slot is leased to the list until it has run or is reset.
    let mut leases = Vec::new();
    for slice in 0..u32::from(of.DepthOrArraySize) {
        for mip in 0..u32::from(of.MipLevels) {
            let (lease, views, cpu, gpu) = pass.lease().unwrap_or_else(|| {
                // Continuing here renders stale depth for this and all
                // subsequent slices/mips. Do not submit a partial plane pass.
                fail(format_args!("could not allocate the required depth-plane view for slice {slice}, mip {mip}"))
            });
            leases.push(lease);
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu };
            // SAFETY: an open list; a slot of our heap; live resources and
            // objects (the pass's own live as long as the process).
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
                list.SetDescriptorHeaps(&[Some(views)]);
                list.SetGraphicsRootSignature(&root);
                list.SetPipelineState(&pipeline);
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                );
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
    holder.hold(Box::new(leases));
}

/// The most of the depth planes' pass's view slots leased at once since the
/// start, and the heaps they took: for the 5-second lines, once there are any.
fn plane_views_line() {
    let Some(pass) = plane_pass() else { return };
    let (most, heaps) = pass.slots.counts();
    if most > 0 {
        // More than one heap means more slots were leased at once than
        // the one heap this pass used to ring through: said at info, so
        // an ordinary log shows whether it happens.
        if heaps > 1 {
            tracing::info!(
                "depth planes' pass view slots since the start: the most leased at once {most}, \
                 in {heaps} heaps of {PLANE_VIEWS}"
            );
        } else {
            tracing::debug!(
                "depth planes' pass view slots since the start: the most leased at once {most}, \
                 in {heaps} heaps of {PLANE_VIEWS}"
            );
        }
    }
}

/// Records into `list` the copy of the subresources `sub` (a barrier's
/// range) of depth texture `depth` into its colour twin (`colour`) or of
/// the twin's into the depth texture, each side where a copy may read or
/// write it: textures of one size in one format family, which the host
/// copies as they are; or, for the twin of a stencil plane, that plane
/// alone and whole, through the twin's buffer.
fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &crate::resource::HostTexture,
    twin: &crate::resource::Twin,
    sub: [u32; 6],
    colour: bool,
) {
    let whole = sub == crate::barriers::WHOLE;
    let [mips, slices, _] = depth.shape();
    let depth = &depth.texture;
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    // shortcut: the depth plane's twin is not given the plane (that is a
    // pass the other way: the plane read by a shader, the twin as its
    // target). The twin then lacks what draws and clears wrote to the
    // plane since shaders last wrote the twin. In the title
    // nothing writes that plane but the twin's pass (its 192 draws against
    // it only test), so the twin lacks nothing. Counted.
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let Some(through) = &twin.through else {
        // SAFETY: an open list and two live textures of one shape.
        unsafe {
            if whole {
                list.CopyResource(to, from);
            } else if sub[1] == 0 {
                list.CopyTextureRegion(&subresource(to, sub[0]), 0, 0, 0, &subresource(from, sub[0]), None);
            } else {
                for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
                    for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                        let index = mip + slice * mips;
                        list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &subresource(from, index), None);
                    }
                }
            }
        }
        return;
    };
    // A stencil plane and its twin: each mip and slice of the plane goes
    // into the buffer, laid out as the host lays the plane out for copies,
    // and from the buffer into the other texture, whole subresources both
    // times. In the depth texture the stencil plane's subresources follow
    // the depth plane's; the twin has the one plane.
    let Some(host) = host() else { return };
    // SAFETY: a live texture.
    let of = unsafe { depth.GetDesc() };
    let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
    let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
    // SAFETY: a plain query writing `planes` footprints.
    unsafe {
        host.device.GetCopyableFootprints(
            &of,
            planes,
            planes,
            0,
            Some(rows.as_mut_ptr()),
            None,
            None,
            None,
        );
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: an open list and live resources; the buffer was made as big
    // as these footprints, and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

/// Whether the runtime records device-removed data at all: always,
/// unless `LARP_D3D12_DRED=0` (or `off`) turns it off. Auto-breadcrumbs
/// and the page-fault record are the runtime's own bookkeeping, set
/// before the device is made; with them only after a crash, the first
/// removal of a run had no fault address and no breadcrumbs to report.
pub(crate) fn dred_capture_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| dred_capture_setting(std::env::var_os("LARP_D3D12_DRED").as_deref()))
}

/// [`dred_capture_on`]'s reading of `LARP_D3D12_DRED`.
fn dred_capture_setting(value: Option<&std::ffi::OsStr>) -> bool {
    match value {
        None => true,
        Some(v) => v != "0" && !v.eq_ignore_ascii_case("off"),
    }
}

/// Whether our detailed device-removed notes are on (`LARP_D3D12_DRED`
/// set on, or the run after a host GPU failure, in every build): a
/// diagnostics build notes every command ([`HostList::note_op`]); a build
/// without, the program of each of the title's draws and dispatches
/// ([`HostList::note_program`]), and objects and lists are named, so the
/// report names the programs the card stood in. That formatting is per
/// command, so it stays gated; the runtime's breadcrumbs
/// ([`dred_capture_on`]) do not.
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("LARP_D3D12_DRED") {
        Some(v) => v != "0" && !v.eq_ignore_ascii_case("off"),
        None => DRED_AFTER_CRASH.load(Ordering::Relaxed),
    })
}

/// With device-removed data on ([`dred_on`]): `list` is called `name` in it.
pub(crate) fn label(list: &ID3D12GraphicsCommandList, name: impl FnOnce() -> String) {
    if dred_on() {
        // SAFETY: a live object; the name is copied. (Without one the data only says less.)
        let _ = unsafe { list.SetName(&windows::core::HSTRING::from(name())) };
    }
}

/// A list's commands as the device-removed data has them, equal ones in a row
/// counted: `begin, barrier x2, dispatch x90`.
fn commands_said(history: &[D3D12_AUTO_BREADCRUMB_OP]) -> String {
    let name = |op: i32| match op {
        0 => "marker",
        3 | 4 => "draw",
        5 => "indirect",
        6 => "dispatch",
        7 => "copy buffer",
        8 => "copy texture part",
        9 => "copy resource",
        11 | 25 => "resolve",
        12..=14 => "clear",
        15 | 45 => "barrier",
        17 => "present",
        18 => "query data",
        26 => "write value",
        42 => "mesh",
        46 => "begin",
        _ => "",
    };
    let mut text = String::new();
    let mut runs = 0;
    for run in history.chunk_by(|a, b| a.0 == b.0) {
        runs += 1;
        if runs > 24 {
            text.push_str(", ...");
            break;
        }
        if !text.is_empty() {
            text.push_str(", ");
        }
        match name(run[0].0) {
            "" => text.push_str(&format!("op {}", run[0].0)),
            known => text.push_str(known),
        }
        if run.len() > 1 {
            text.push_str(&format!(" x{}", run.len()));
        }
    }
    text
}

/// The launch found the run before ended in a host GPU failure
/// ([`dred_after_crash`]): device-removed data is on for this run unless
/// `LARP_D3D12_DRED` says otherwise, so that a failure again names the
/// commands the card stood in. (ka1qux/clancy-larp 90dc05b4.)
static DRED_AFTER_CRASH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Device-removed data for this run, the last one having ended in a host GPU
/// failure (`larp run`, before the device is made). `LARP_D3D12_DRED=0`
/// keeps it off.
pub fn dred_after_crash() {
    DRED_AFTER_CRASH.store(true, Ordering::Relaxed);
}

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
static MESH_GROUPS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The indirect budget the lists spent since the last frame line (a run
/// late, as [`MESH_GROUPS`]): the most one list's run spent, and the runs
/// that spent all of it (their later records ran empty).
static BUDGET_SPENT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the clamp noted about the records it bounded (budget words 5 and
/// 6, taken as [`MESH_GROUPS`] is): those whose counts it changed, and
/// all.
#[cfg(feature = "diagnostics")]
static CLAMP_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`LARP_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `LARP_D3D12_DRED` on).
#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_some())
}

/// [`timing`] for the other modules.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_run() -> bool {
    timing()
}

/// The heap a host resource was made in, as the device says
/// (diagnostics): its type, and for a custom heap its memory pool (L0 the
/// PC's memory, L1 the card's) and CPU page property.
#[cfg(feature = "diagnostics")]
pub(crate) fn heap_kind(resource: &ID3D12Resource) -> String {
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a plain query of a live resource.
    if unsafe { resource.GetHeapProperties(Some(&mut heap), None) }.is_err() {
        return "heap unknown (reserved?)".into();
    }
    match heap.Type.0 {
        1 => "default".into(),
        2 => "upload (PC memory)".into(),
        3 => "readback (PC memory)".into(),
        5 => "gpu-upload (card memory)".into(),
        4 => format!(
            "custom {} cpu-page {}",
            match heap.MemoryPoolPreference.0 {
                1 => "L0 (PC memory)",
                2 => "L1 (card memory)",
                _ => "pool unknown",
            },
            match heap.CPUPageProperty.0 {
                1 => "not-available",
                2 => "write-combine",
                3 => "write-back",
                _ => "unknown",
            }
        ),
        t => format!("type {t}"),
    }
}

/// Whether host objects are named: with device-removed data on, whose
/// report names the allocations a page fault hit; with NVIDIA's Aftermath
/// on (`crate::aftermath`, a build with the `aftermath` feature), whose dump names the resource a faulting
/// address lay in, alive or destroyed; or with `LARP_NAME_OBJECTS` set
/// (in every build), for a report taken outside the program: the same dump
/// through Nsight's crash-dump monitor (under vkd3d-proton the names reach
/// the driver only with `debug_utils` in `VKD3D_CONFIG`).
/// `crate::aftermath::wanted`, in a build with the `aftermath` feature.
fn aftermath_wanted() -> bool {
    #[cfg(feature = "aftermath")]
    return crate::aftermath::wanted();
    #[cfg(not(feature = "aftermath"))]
    false
}

pub(crate) fn names_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        dred_on() || aftermath_wanted() || std::env::var_os("LARP_NAME_OBJECTS").is_some()
    })
}

/// Names a host object for such a report ([`names_on`]).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    if names_on()
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
struct Counted {
    /// Not reset since it was made.
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping and its host GPU address.
struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    /// In a GPU upload heap ([`SCRATCH_ON_CARD`]): the card may copy into it
    /// ([`fill_late`]); an upload heap's buffer may only be read.
    card: bool,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;

/// Where `len` bytes on `align` lie in a chunk of which `used` are taken,
/// and what is taken with them.
fn scratch_span(used: u64, len: u64, align: u64) -> (u64, u64) {
    let at = used.next_multiple_of(align);
    (at, at + len)
}

#[cfg(test)]
#[test]
fn packed_words_lie_between_views_on_256_bytes_and_within_the_chunk() {
    let (first, used) = scratch_span(0, 4, 4);
    let (second, used) = scratch_span(used, 12, 4);
    let (view, used) = scratch_span(used, 256, 256);
    assert_eq!((first, second, view, used), (0, 4, 256, 512));
    assert_eq!(scratch_span(used, 4, 4), (512, 516));
    // Views alone lie as they always did: each a multiple of 256 after the last.
    assert_eq!(scratch_span(scratch_span(0, 512, 256).1, 256, 256), (512, 768));
    // The last word of a chunk fits; a view that begins there does not.
    assert_eq!(scratch_span(SCRATCH_FIRST - 4, 4, 4).1, SCRATCH_FIRST);
    assert!(scratch_span(SCRATCH_FIRST - 4, 256, 256).1 > SCRATCH_FIRST);
}

/// Whether a stage's table lists lie on 4 bytes in the list's scratch
/// memory ([`HostList::scratch_words`]).
///
/// `LARP_LIST_WORDS_PACKED=0|1` (default 1). A list of six words took 256
/// bytes, so the lists of a frame, some 13,000, lay over 3.3 MB of upload
/// memory and a list with over a thousand of them went on to a 4 MiB chunk;
/// packed, they are one after another, and the shader reads them at the same
/// offsets it is given.
/// `LARP_LIST_OPEN_LATE` (on; `0` turns it off): a title list's reset leaves its host list closed
/// and on no allocator, and the first host command recorded into it opens it
/// ([`HostList::list`]). A list that records none (a wait, a value write, state no draw
/// follows) is never opened, closed or sent: the host's reset and close of it, and its
/// allocator's turn, are not spent. Counted either way: the title lists closed with no host
/// command, and of them those never opened.
pub(crate) mod open_late {
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

    static ON: AtomicU8 = AtomicU8::new(2);
    /// Since the last report: title lists closed, of them with no host command, of them never
    /// opened.
    static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    #[inline]
    pub(crate) fn on() -> bool {
        match ON.load(Relaxed) {
            2 => {
                let on = crate::perf_flags::speed_on("LARP_LIST_OPEN_LATE");
                ON.store(u8::from(on), Relaxed);
                on
            }
            on => on == 1,
        }
    }

    pub(super) fn closed() {
        COUNTS[0].fetch_add(1, Relaxed);
    }

    pub(super) fn closed_unused() {
        COUNTS[1].fetch_add(1, Relaxed);
    }

    pub(super) fn closed_unopened() {
        COUNTS[2].fetch_add(1, Relaxed);
    }

    /// With the counts of draws (`LARP_DRAW_CALLS`): the counts since the last report, a frame.
    pub(crate) fn report(frames: f64) {
        let [closed, unused, unopened] = [0, 1, 2].map(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0));
        tracing::info!(
            "title lists closed (LARP_DRAW_CALLS), per frame: {closed:.1}, of them with no host command {unused:.1}, \
             of them never opened {unopened:.1} (LARP_LIST_OPEN_LATE)"
        );
    }
}

pub(crate) mod words_packed {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

    static ON: AtomicU8 = AtomicU8::new(2);

    #[inline]
    pub(crate) fn on() -> bool {
        match ON.load(Relaxed) {
            2 => {
                let on = crate::perf_flags::speed_on("LARP_LIST_WORDS_PACKED");
                ON.store(u8::from(on), Relaxed);
                on
            }
            on => on == 1,
        }
    }
}
/// A list's first chunk: most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
const SCRATCH_FIRST: u64 = 256 << 10;
/// The most bytes of chunks kept while no list holds them: by the card's budget
/// ([`crate::cardmem::scratch_spare_bytes`], `LARP_SCRATCH_SPARE_MB`), 128 MiB on a large card,
/// 64 MiB under a 9 GiB budget, 32 MiB under 4.5 GiB. The spare is idle card memory (where the
/// chunks are card-mapped); past the cap a chunk is freed and the next list makes its own.
/// Settled at the first chunk given back, when the host and its budget are there.
fn spare_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("LARP_SCRATCH_SPARE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let most = crate::cardmem::scratch_spare_bytes(crate::cardmem::start_budget(), asked);
        tracing::info!(
            mib = most >> 20,
            budget_mib = crate::cardmem::start_budget() >> 20,
            "list scratch: chunks kept while no list holds them, at most this (LARP_SCRATCH_SPARE_MB)"
        );
        most
    })
}

// Lists share their scratch chunks: a list takes a chunk when it first
// needs one, a small one first, and gives all of them back when it is
// reset or dropped, for the next list ([`SPARE`]). A list that kept every
// chunk it ever took (4 MiB each) for as long as it lived, used or not,
// and the host lists of held submissions, which live for one submission,
// each making theirs anew: some 57 upload buffers of 4 MiB made, zeroed
// and freed per frame of gameplay.

/// The lists' scratch memory (what draws read of constant buffer views
/// filled at submission, root views not on a 256-byte line, made
/// rectangles, replay tables) is in the card's memory, mapped for the CPU
/// to write, where the host has such heaps.
///
/// Upload memory is where vkd3d-proton chooses: in the card's memory
/// through the large BAR, within a budget of a sixteenth of the card, as
/// long as nothing was ever made in a GPU upload heap; from the first such
/// buffer on (the walks' page directory, `crate::memory`, or windows with
/// [`crate::shadow`]'s mapped windows) every upload buffer made is in the
/// PC's memory ("UPLOAD_HEAP memory will not use ReBar memory because the
/// game has allocated memory from the GPU_UPLOAD_HEAP in the past",
/// `libs/vkd3d/memory.c`), and every draw's constants are read over the
/// bus. A buffer asked for in a GPU upload heap is in the card's memory
/// whatever was made before. The CPU only writes scratch memory (fills at
/// submission, tables when recording); nothing reads it back.
///
/// Scratch chunks made in the card's memory, and their bytes.
pub(crate) static SCRATCH_ON_CARD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A buffer of `size` bytes for scratch memory: in the card's memory
/// ([`SCRATCH_ON_CARD`]) if the host can, else upload memory.
#[track_caller]
/// A buffer of `size` bytes the card reads and this process writes, mapped for the run: the
/// published tables' lists (`crate::tabledirect`). In the card's memory where the host maps
/// it, else upload memory, as a list's scratch chunk.
pub(crate) fn arena_buffer(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let host = host()?;
    let made = scratch_buffer(host, size)?;
    name(&made.0, || format!("published table lists {size:#x}"));
    Some(made)
}

fn scratch_buffer(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if let Some(made) = host.card_mapped_buffer(Pool::Bind, size) {
        crate::made::at("card-mapped buffer", size);
        SCRATCH_ON_CARD[0].fetch_add(1, Ordering::Relaxed);
        SCRATCH_ON_CARD[1].fetch_add(size, Ordering::Relaxed);
        return Some(made);
    }
    host.upload_buffer(Pool::Bind, size)
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0 }
    }

    /// A kept thing of `size` bytes, the one given last.
    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data) = scratch_buffer(host, size)?;
    name(&buffer, || "list scratch".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    // SAFETY: as above; a plain query.
    let card = unsafe {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        buffer.GetHeapProperties(Some(&mut heap), None).is_ok() && heap.Type.0 == 5 // GPU_UPLOAD
    };
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        card,
    })
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`spare_most`] and
/// without the pool.
fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            match spare.give(chunk, size, spare_most()) {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before. As `sync`.
    check: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// One dword per piece compared, set where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    differs: (ID3D12Resource, usize, u64),
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    fetched: Option<(ID3D12Resource, usize, u64)>,
    /// When (coarse ms) `fetched` was last made or used; it goes when idle
    /// ([`trim_card_fetched`]).
    fetched_used: u64,
    /// The dwords of `differs` taken by plans whose results were not read
    /// yet.
    taken: u32,
    /// Plans made and not done with (`Host::card_done`).
    out: u32,
    /// The fetch inside flights ([`inflight_fetch`]), if it is on and was
    /// made.
    inflight: Option<CardInflight>,
}

/// What the fetch inside flights needs ([`inflight_fetch`], [`CARD_FETCH`]).
struct CardInflight {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// PC memory, mapped (buffer, mapping, bytes): dword 0 the counter of
    /// tickets, then one dword per dword of `CardWork::differs`, the entry
    /// of that piece.
    table: (ID3D12Resource, usize, u64),
    /// PC memory, mapped (buffer, mapping, slots of [`INFLIGHT_SLOT`]
    /// bytes): where the pieces come down.
    fetched: (ID3D12Resource, usize, u32),
    /// Every ticket below it belongs to a landed flight: its slot may be
    /// written over. Raised by the thread that lands flights; read when a
    /// compare's list is recorded (an older value only gives fewer slots).
    landed: u32,
    /// What fetches the old way brought (copy, offsets, and the highest
    /// send whose lists were surely on the queue ahead of the fetch: its
    /// order of the queue less one). A flight sent at or before that ran
    /// ahead of the fetch, so the CPU's side holds those bytes as the card
    /// had them after the flight, or newer: the flight's own slot is older
    /// there and is not merged there. Dropped once every flight sent up to
    /// it has landed.
    brought: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)>,
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

pub(crate) fn root_param_constants(
    shader_register: u32,
    num_32bit_values: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
                Num32BitValues: num_32bit_values,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_param_descriptor(
    parameter_type: D3D12_ROOT_PARAMETER_TYPE,
    shader_register: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: parameter_type,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// Serializes and creates a root signature from `params` without relying on
/// HLSL `[RootSignature(...)]`, which Wine's `vkd3d-shader` drops.
pub(crate) fn root_signature_from_params(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
) -> windows::core::Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    // SAFETY: `desc` points at the live `params` slice and the serialized
    // blob bytes are consumed completely before `blob` is dropped.
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

pub(crate) fn card_compare_root_signature(
    device: &ID3D12Device,
) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 6),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// [`CARD_FETCH`]'s root signature: 8 constants, the copy, the tickets'
/// table, the slots and the compare's results.
pub(crate) fn card_fetch_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 8),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        ],
    )
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, a group of 64 threads per 64 KiB piece (cut at
/// multiples of 64 KiB of title memory, as `Shadow::card_piece` cuts
/// them): `differs` gets a dword per piece, 1 where a byte differs. The
/// constants: the first piece, where the copy starts in its piece 0, the
/// copy's buffer in bytes (a multiple of 64 KiB), the pieces, the first
/// piece's dword in `differs` in bytes, and 0 (the hashes are stored) or
/// else compared with those stored (2: and then stored). `hashes` holds
/// 16 bytes per piece: the hash of its bytes when they were last sent up
/// (or hashed whole, the first time). The offsets are widened to 16 bytes;
/// buffers are multiples of 64 KiB, and a piece flagged for a byte just
/// outside the range costs a fetch that finds nothing.
///
/// The threads take the piece's 16-byte steps in turn, 64 each, and their
/// hashes are summed. One thread per piece made 4,096 loads one after the
/// other, so a pass took milliseconds however few its pieces, and a wide
/// one left the card's load units waiting. A change in the steps of one
/// thread always changes that thread's hash; the last mixing keeps changes
/// in several threads from cancelling out in the sum.
/// Written with structured buffers of dwords, the root signature
/// [`card_compare_root_signature`]'s, a group's hashes summed by its first
/// thread from shared memory, no atomics there: the author's
/// `ByteAddressBuffer`/`Load4` form and embedded root signature are not
/// taken by Wine's own compiler (vkd3d-shader, `D3DCOMPILER_DLL=`); under Wine
/// Microsoft's is loaded. Whether Wine's takes the shared memory and
/// the group barrier is not checked. A compile failure turns copies in the
/// card's memory off (`make_card_work`).
/// shortcut: the final mixing is not one-to-one, so a change in one thread's
/// steps changes its hash before that mixing, not certainly after it.

pub(crate) const CARD_COMPARE_WIDE: &str = r#"
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint compare;
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> hashes : register(u0);
RWStructuredBuffer<uint> differs : register(u1);
groupshared uint4 part[64];
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint piece = first + group.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) ^ ((t + 1u) * 0x9E3779B1u);
    [loop]
    for (uint at = lo + t * 16u; at < hi; at += 1024u) {
        uint w = at / 4u;
        uint4 v = uint4(now[w], now[w + 1u], now[w + 2u], now[w + 3u]);
        h = (h ^ v) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    // Two rounds in which every word goes into every other.
    h = (h ^ (h >> 16)) * 0x85EBCA6Bu;
    h += h.yzwx;
    h = (h ^ (h >> 13)) * 0xC2B2AE35u;
    h += h.zwxy;
    h ^= h >> 16;
    part[t] = h;
    GroupMemoryBarrierWithGroupSync();
    if (t != 0u || group.x >= pieces) return;
    uint4 all = uint4(0u, 0u, 0u, 0u);
    [loop]
    for (uint i = 0u; i < 64u; i++) {
        all += part[i];
    }
    uint hw = piece * 4u;
    if (compare != 0u) {
        uint4 old = uint4(hashes[hw], hashes[hw + 1u], hashes[hw + 2u], hashes[hw + 3u]);
        differs[(out_at / 4u) + group.x] = any(all != old) ? 1u : 0u;
        if (compare == 2u) {
            hashes[hw] = all.x;
            hashes[hw + 1u] = all.y;
            hashes[hw + 2u] = all.z;
            hashes[hw + 3u] = all.w;
        }
    } else {
        hashes[hw] = all.x;
        hashes[hw + 1u] = all.y;
        hashes[hw + 2u] = all.z;
        hashes[hw + 3u] = all.w;
    }
}
"#;

/// Whether the pieces a flight's compare flags come down to the PC inside
/// the flight itself: with [`late`].
///
/// With the relay the thread that lands flights fetched the flagged pieces
/// with a list of its own on the host's queue, the one the submitting
/// thread keeps filling: the fetch ran behind every flight sent meanwhile.
/// Measured on an RTX 3070 Laptop: 140.9 ms a frame of that thread waiting
/// for fetches, for 63 pieces (3.2 MB) in about five fetches, some 28 ms a
/// fetch spent queued behind newer flights; and the submitting thread
/// waited 81.7 ms a frame in "title memory read" settles for that thread.
///
/// So the compare's list does the fetch: right behind the
/// compare, [`CARD_FETCH`] copies each piece it flagged into a slot of a
/// buffer in the PC's memory ([`CardInflight`]), so when the flight's fence
/// is reached its bytes are there, and the landing merges them
/// (`Shadow::card_merge_relay`) with no list, signal or wait of its own.
/// The merge's "fetched after" is the flight's own send number
/// (`CardPlan::sent_as`): see [`Host::relay_card_back`] for why that is
/// exact and when a landing falls back to the old fetch.
///
/// One run (RTX 5090, fetching inside flights): 1,446 pieces (89 MB) a frame merged with no
/// fetch of their own, none fetched the old way, none overflowing the
/// slots; the relay's waits for fetches went from 78.8 ms a frame (in an earlier run) to
/// 0, the settles for title memory read from 77 to 44 ms a frame, the frame
/// from 255-310 ms to 210-232 ms, the picture right. What it costs where
/// nothing is flagged: one dispatch of one group per compared piece, behind
/// the compare in the same list, that writes the piece's table entry.
fn inflight_fetch() -> bool {
    late()
}

/// The bytes of the PC's memory pieces fetched inside flights go to
/// ([`inflight_fetch`]): 64 MiB, 1,024 slots ([`inflight_slots`]). A
/// flight whose flagged pieces find no free slot lands the old way.
const INFLIGHT_FETCH_BYTES: u64 = 64 << 20;

/// A slot of [`CARD_FETCH`]: a 64 KiB piece as the compare cuts it, widened
/// to 16 bytes at both ends (one more 16-byte step where the copy does not
/// start at a multiple of 16 in its piece).
pub(crate) const INFLIGHT_SLOT: u64 = (64 << 10) + 16;

/// The slots for `bytes` asked of [`INFLIGHT_FETCH_BYTES`]: one per 64 KiB,
/// rounded down to a power of two (at least 1, at most 2^15: the shader's
/// byte offsets into the slots are 32-bit), so that
/// `ticket % slots` runs on without a jump when the 32-bit ticket wraps
/// (2^32 is a multiple of it; with 1,023 slots it would jump by 4 and two
/// tickets in the air could share a slot). The buffer is `slots` times
/// [`INFLIGHT_SLOT`], a little over `bytes`.
pub(crate) fn inflight_slots(bytes: u64) -> u32 {
    let wanted = (bytes >> 16).clamp(1, 1 << 15);
    1u32 << (63 - wanted.leading_zeros())
}

/// [`CARD_FETCH`]'s table entry for a piece the compare did not flag.
pub(crate) const INFLIGHT_NONE: u32 = 0xffff_ffff;

/// Where piece `i` of `span` starts in its [`CARD_FETCH`] slot, as an
/// offset of the copy: the compare's lower bound of the piece, widened down
/// to 16 bytes ([`CARD_COMPARE_WIDE`], before clamping to the declared range).
/// What `Shadow::card_piece` gives for the piece lies at or above it, and
/// within [`INFLIGHT_SLOT`] of it.
pub(crate) fn inflight_piece_from(span: &crate::shadow::CardSpan, i: u32) -> usize {
    let lo = (span.first + i) as usize * 65536;
    let lo = lo.saturating_sub(span.skew as usize);
    lo & !15
}

/// Whether the ticket `k` of [`CARD_FETCH`]'s counter gets a slot, with
/// every ticket below `floor` landed and `slots` slots: the slot is
/// `k % slots`. The tickets of flights still in the air are at or above
/// `floor` (they are taken in the order the compares run, which is the
/// line's: two compares on different host queues are ordered by a wait,
/// [`meet`]; and flights land in the line's order), so two that get a
/// slot are fewer than `slots` apart and never share one. The arithmetic
/// of the shader.
pub(crate) fn inflight_gets_slot(k: u32, floor: u32, slots: u32) -> bool {
    k.wrapping_sub(floor) < slots
}

/// The fetch inside a flight ([`inflight_fetch`]), run in the compare's list
/// right behind the compare of a declared range (a UAV barrier between):
/// one group per piece (looping where a range has more than 65,535); where
/// `differs` flags the piece, its first thread takes a ticket of the
/// counter (`table`'s dword 0) and, if [`inflight_gets_slot`], the group
/// copies the piece, cut and widened as the compare hashes it, into slot
/// `ticket % slots` of `fetched`. Every piece's entry in `table` (dword 1 +
/// its dword in `differs`) is written: the ticket, also one that got no
/// slot (the landing repeats the test with the plan's `landed`), or
/// [`INFLIGHT_NONE`].
/// Written as [`CARD_COMPARE_WIDE`] is (structured buffers of dwords, the root
/// signature [`card_fetch_root_signature`]'s), not as the author's
/// `ByteAddressBuffer` form with an embedded root signature, which Wine's
/// own compiler does not take.
pub(crate) const CARD_FETCH: &str = r#"
#define SLOT 65552u
#define NONE 0xffffffffu
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint landed;   // every ticket below it is landed
    uint slots;    // slots of `fetched`
    uint groups;   // groups dispatched
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> differs : register(u0);
RWStructuredBuffer<uint> table : register(u1);
RWStructuredBuffer<uint> fetched : register(u2);
groupshared uint ticket;
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    [loop]
    for (uint i = group.x; i < pieces; i += groups) {
        if (t == 0u) {
            uint entry = NONE;
            if (differs[(out_at / 4u) + i] != 0u) {
                uint k;
                InterlockedAdd(table[0], 1u, k);
                entry = k;
            }
            table[1u + (out_at / 4u) + i] = entry;
            ticket = entry;
        }
        GroupMemoryBarrierWithGroupSync();
        uint k = ticket;
        GroupMemoryBarrierWithGroupSync();
        if (k != NONE && (k - landed) < slots) {
            uint piece = first + i;
            uint lo = piece * 65536u;
            lo = lo > skew ? lo - skew : 0u;
            uint hi = min((piece + 1u) * 65536u - skew, size);
            lo = lo & ~15u;
            hi = (hi + 15u) & ~15u;
            uint into = (k % slots) * (SLOT / 4u);
            [loop]
            for (uint at = lo + t * 16u; at < hi; at += 1024u) {
                uint w = at / 4u;
                uint d = into + (at - lo) / 4u;
                fetched[d] = now[w];
                fetched[d + 1u] = now[w + 1u];
                fetched[d + 2u] = now[w + 2u];
                fetched[d + 3u] = now[w + 3u];
            }
        }
    }
}
"#;

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One declared range of a copy in the card's memory, in a submission.
struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results.
    at: u32,
    /// Whether the card compares it; else every piece is fetched.
    compared: bool,
}

/// What a submission does for copies in the card's memory.
struct CardPlan {
    ranges: Vec<CardRange>,
    /// The compare, run after the submission's lists.
    check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (whether the compare, the
    /// list), given back by `Host::card_done`.
    lists: Vec<(bool, Prelude)>,
    /// With [`late`], the number of this plan's send of changed ranges
    /// (`QUEUE_ORDER`); else 0.
    sent_as: u64,
    /// Whether the compare's list fetches the flagged pieces itself
    /// ([`inflight_fetch`]): every compared range has its [`CARD_FETCH`].
    inflight: bool,
    /// The `CardInflight::landed` its [`CARD_FETCH`] was told: which of its
    /// tickets got a slot ([`inflight_gets_slot`]).
    inflight_landed: u32,
}

/// What made a copy or fill step (`Step::Copy`, `Step::Fill`), for the
/// steps' counts (`crate::safecopy::steps_line`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StepFrom {
    /// The title's buffer-region copy (`list.rs`, `copy_buffer_region`).
    CopyRegion,
    /// The title's copy of a whole buffer (`list.rs`, `copy_resource`).
    CopyResource,
    /// A constant buffer view in a descriptor table (`draw.rs`).
    FillTable,
    /// A root constant buffer view not on 256 bytes (`draw.rs`,
    /// `root_view`).
    FillRoot,
    /// A block the list handed out to the title (`draw.rs`,
    /// `upload_view`).
    FillUpload,
    /// A texture copy's source footprint in a buffer (`list.rs`).
    FillFootprint,
}

impl StepFrom {
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 6;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ALL: [StepFrom; Self::N] =
        [Self::CopyRegion, Self::CopyResource, Self::FillTable, Self::FillRoot, Self::FillUpload, Self::FillFootprint];

    #[cfg(feature = "diagnostics")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CopyRegion => "title buffer-region copies",
            Self::CopyResource => "title whole-buffer copies",
            Self::FillTable => "fills for table constant views",
            Self::FillRoot => "fills for root constant views not on 256 bytes",
            Self::FillUpload => "fills of upload blocks",
            Self::FillFootprint => "fills of texture copy footprints",
        }
    }
}

/// One piece of submission-time work, in recorded order.
enum Step {
    /// A copy into title memory (destination, source, bytes, what made
    /// it): the title's buffer copies, which later refreshes must see.
    Copy(usize, usize, usize, StepFrom),
    /// A copy of title memory into the list's own upload memory
    /// (destination, source, bytes, what made it).
    Fill(usize, usize, usize, StepFrom),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes. With who asked (diagnostics, `crate::askwhy`).
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only.
    Host(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, reading title memory `(address, bytes)`.
    HostRead(usize, usize, Box<dyn Fn() + Send>),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings exactly a range (address, bytes) of a buffer's host copy up
    /// to date, copied whole from title memory with nothing asked of the
    /// guards: a root view read by the engine's size (`crate::rootsize`).
    /// The checks of submissions sent ahead ([`late`]) take it as a read of
    /// title memory, as they take a `Refresh`; it is never done on the card
    /// behind the flights ([`plan_card_order`]).
    Exact(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
}

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
#[derive(Default)]
struct Deferred {
    /// Destination, source, bytes.
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    kept: Vec<windows::core::IUnknown>,
    /// The objects of `kept`, by interface pointer: each is kept once
    /// however often the list's commands name it.
    kept_ids: FastSet<usize>,
    /// Host copies whose card buffer is the layer's that the list's commands
    /// read or write, each once, by pointer ([`HostList::hold_copy`]).
    copies_held: FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
    /// What else the list's commands need alive until it has run: a DLSS
    /// feature it evaluated (`crate::dlss`).
    held: Vec<Box<dyn std::any::Any + Send>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    refreshed: FastSet<(usize, usize, usize)>,
    /// Textures the list has used ([`HostList::first_use`]).
    textures: FastSet<usize>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    /// For `crate::copyback`: the textures the list moved into a write
    /// state, by resource, with their host copies.
    wrote: FastMap<usize, std::sync::Arc<crate::resource::HostTexture>>,
    /// For `crate::copyback`: the copies into textures' readback buffers
    /// recorded behind the list's submission, counted once it has run.
    texture_backs: Vec<crate::copyback::Back>,
    /// For `crate::copyback`: the ranges of readback objects the list
    /// declared written, grouped by the copy for each generation.
    readbacks: Vec<crate::copyback::readbacks::Writes>,
    /// For `crate::copyback`: the copies of readback objects recorded
    /// behind the list's submission, landed once it has run.
    readback_backs: Vec<crate::copyback::readbacks::Back>,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    budget_zeroed: bool,
    /// The bytes of the indirect scratch buffer the clamps of this
    /// recording wrote, from its start ([`HostList::indirect_slot`]).
    indirect_used: u64,
    /// Buffer objects (`crate::bufobj`) the list used while a write lock
    /// on them was open, each once: their bytes go up at its submission.
    open_uses: Vec<std::sync::Arc<crate::bufobj::Object>>,
    /// Fills of table constant views done at the list's close instead of
    /// as steps (`crate::fillclose`).
    at_close: crate::fillclose::AtClose,
    /// Diagnostics: the constants the list reads in the heap view, and
    /// their bytes at its submission (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    heap_constants: crate::constcheck::Held,
    /// Diagnostics, with the fed heap's check: the ranges of the fed heap
    /// the list's binds read, compared at its submission with what went up
    /// (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    fed_reads: crate::heapfeed::Reads,
    /// The list ends at a bottom-of-pipe value write that a queue may wait
    /// for (`crate::list`'s cut at such a write): its submission signals
    /// the host queue's fence right behind it ([`Host::submit`]).
    ends_at_write: bool,
}

impl Deferred {
    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }
}

impl Deferred {
    /// What dropping it and taking a new one did, keeping the containers'
    /// capacity ([`Reuse`]): the counts of [`Drop`] first, then each field
    /// in the order of its declaration, the order they were dropped in.
    fn clear(&mut self) {
        let Deferred {
            copies,
            uploads,
            upload_bytes,
            kept,
            kept_ids,
            copies_held,
            held,
            refreshed,
            textures,
            writes,
            backs,
            wrote,
            texture_backs,
            readbacks,
            readback_backs,
            budget_zeroed,
            indirect_used,
            open_uses,
            at_close,
            #[cfg(feature = "diagnostics")]
            heap_constants,
            #[cfg(feature = "diagnostics")]
            fed_reads,
            ends_at_write,
        } = self;
        ALIVE[6].fetch_sub(uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(*upload_bytes, Ordering::Relaxed);
        copies.reuse();
        uploads.reuse();
        *upload_bytes = 0;
        kept.reuse();
        kept_ids.reuse();
        copies_held.reuse();
        held.reuse();
        refreshed.reuse();
        textures.reuse();
        writes.reuse();
        backs.reuse();
        wrote.reuse();
        texture_backs.reuse();
        readbacks.reuse();
        readback_backs.reuse();
        *budget_zeroed = false;
        *indirect_used = 0;
        open_uses.reuse();
        at_close.reuse();
        #[cfg(feature = "diagnostics")]
        heap_constants.reuse();
        #[cfg(feature = "diagnostics")]
        fed_reads.reuse();
        *ends_at_write = false;
    }
}

/// The most bytes of capacity one container of a list's ([`Deferred`],
/// `crate::draw::State`) keeps across the list's reset; one that grew
/// past it is let go and starts empty, as every one did before. A list's
/// reset dropped every container, and each recording grew them again
/// (a run's profile: heap allocation 6% of the recording threads'
/// samples, with the vectors' and maps' growth among it). The bound keeps
/// one large recording from holding its memory for the run on a host list
/// that later records little (host lists move between the title's lists
/// through `crate::list`'s idle ones; rtoff1 had 887 alive), and bounds
/// what clearing a map costs (it walks the map's whole capacity). Not
/// measured: how large lists' containers grow.
pub(crate) const KEEP_BYTES: usize = 256 << 10;

/// The per-list maps' and sets' hasher: their keys are pointers,
/// addresses and small numbers the layer makes, each mixed once
/// (`crate::descriptor::stage::KeyHasher`) in place of SipHash.
pub(crate) type FastHash = std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>;
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, FastHash>;
pub(crate) type FastSet<K> = std::collections::HashSet<K, FastHash>;

/// Emptied for the next use, with its capacity kept up to [`KEEP_BYTES`].
/// The elements are dropped in the same order either way.
pub(crate) trait Reuse {
    fn reuse(&mut self);
}

impl<T> Reuse for Vec<T> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<T>()) > KEEP_BYTES {
            *self = Vec::new();
        } else {
            self.clear();
        }
    }
}

impl<K, V, S: Default> Reuse for std::collections::HashMap<K, V, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<(K, V)>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl<K, S: Default> Reuse for std::collections::HashSet<K, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<K>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

/// Whether a queue's submissions go to the card without a wait for each:
/// always but in the timing run (`LARP_GPU_TIMING`, which waits for
/// every list on its own).
///
/// Every submission was prepared, sent, waited for and copied back before
/// the next one was looked at, so the card stood idle while we prepared
/// and we stood idle while it ran: in one run a frame of 446 ms is 134 ms of
/// preparing, 194 ms of waiting and 78 ms of copying back, one after the
/// other, on the one thread that submits.
///
/// So a queue's submission is sent and joins a line of "flights"
/// ([`Flight`]); the thread goes on to the next one while the card runs.
/// A thread of its own ([`relay_worker`]) lands flights as soon as the
/// card has run them, in the order they were sent and without the
/// submission lock: it fetches and merges what their shaders wrote to
/// copies in the card's memory, compares and merges the other copies,
/// frees the flights' ranges, and then does their read-backs, their
/// bottom-of-pipe writes and the fence signals behind them, in the line's
/// order. The submitting thread meanwhile prepares and sends the next
/// submissions. Where the title, or our own preparing, can observe what
/// the flights do, [`Host::settle`] waits until that thread has landed
/// what is in the air. Those points, exactly:
///
/// 1. a synchronous submission of ours ([`Host::execute`]): a read-back or
///    map of a texture, a clear or upload run at once;
/// 2. the next submission reads title memory that a flight's shaders may
///    write: a title buffer copy, a fill of upload memory, a texture's
///    memory, any step that runs code of ours on title memory
///    ([`late_blocked`]); a read that runs no code of ours waits only
///    until the flights that declared that memory have landed, not for
///    everything in the air (the walls of the first room were found drawn
///    in every run with this and in fewer than half without it);
/// 3. the next submission refreshes a range of a host copy that a flight's
///    shaders may write, the title wrote a page of it since it was last
///    copied, and the bytes the title changed cannot be put in beside the
///    flights' writes ([`stale_under_flights`], below);
/// 4. a queue stands at a wait for a memory value that no flight's
///    bottom-of-pipe write is known to satisfy, at an address a flight may
///    write ([`late_met`]);
/// 5. the title blocks on a fence without an event;
/// 6. the flights hold [`LATE_MOST`] host lists: it waits until there are
///    fewer, not until there are none.
///
/// What the title is told (bottom-of-pipe writes, fence values) is told
/// when the card has really run the work, later than before and never
/// earlier; a fence signalled on a queue while flights are in the air is
/// set behind them. A wait for a memory value that a flight's
/// bottom-of-pipe write satisfies counts as met: the waiting part goes to
/// the card behind the fence signal right after the list that ends at the
/// write (the flight's own signal for a write no wait had named when it
/// was recorded), which is the order the wait asks for.
///
/// With every settle done on the thread that holds the submission lock
/// (wait for everything in the air, copy back with the card standing, only
/// then go on preparing) the frame stayed a relay: the card worked about
/// 242 ms of it and one thread prepared, waited and copied back for about
/// 220. What makes landing on another thread safe is in
/// `crate::shadow`'s notes on the relay (ranges counted per flight; a merge that never
/// stores into memory the card may be writing; sends to card copies
/// numbered) and here: flights land in the order of [`LINE`] by one
/// thread, so a later flight's results never reach title memory before an
/// earlier flight's; the compare on the card stores the hash it made, so
/// each flight's compare flags exactly what changed since the compare
/// before it, however late the pieces are fetched; the fetch goes to the
/// queue under [`QUEUE_ORDER`], which says which sends of title bytes the
/// card had received when it ran.
///
/// Where the title wrote a page that lies in a range a flight's shaders
/// may write, the bytes the title changed are found (the page as it is now
/// against what the copy held when the flight was prepared) and put into
/// the copy, and only those: what the flight's shaders write beside them
/// stays (`Shadow::merge_under_writes`). The flights are settled for it
/// only where that cannot be done: memory that is not write-watched, or a
/// copy in the card's memory with more changed runs than a submission
/// should send up one by one. Settling there instead settled the flights
/// five times a frame of twelve in one run, each time with the card's work
/// still to wait for: 172 ms a frame of waiting were left of 200. What
/// differs from settling first: a byte both the title and a flight's
/// shader wrote is the title's if the shader wrote it first, the shader's
/// if it wrote it afterwards; settled first it was always the shader's.
/// The title writing a byte a shader of its own is writing is a race on
/// the console too.
///
/// The present is no point where flights are settled either. The copy to
/// the back buffer is sent as a flight of its own (`Host::execute_own`, a
/// list of its own for each present in the air) and the swap chain is told
/// to present behind it; the queue's call returns, and the card finishes
/// the frame while the title records the next one. What is left out with
/// it: the look whether the presented frame is black (diagnostics; it
/// reads the frame back at once). A frame that is saved or listed is
/// presented the old way. Once every second and a half a submission
/// settles the flights all the same, for the sweep that lets idle host
/// objects go (it needs nothing in the air).
///
/// What it assumes beyond today: memory the title rewrites between two of
/// its submissions, without waiting for the first, may be seen by the
/// first's shaders (as on the console, where the card reads title memory
/// when it runs, not when the list is submitted).
pub(crate) fn late() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_none())
}

/// Told when something joins [`LINE`], for the thread that lands flights
/// ([`late`]); [`LINE_MOVED`] stays the word for the thread that looks at
/// what queues hold.
static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Told when flights have landed ([`late`]): who waits for that looks
/// again, and the lander ([`lander`]) takes their lists.
static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

/// With [`late`], the order of what we put on the queue: the number of
/// sends of changed ranges to copies in the card's memory so far
/// (`Host::card_before`). Held from the taking of the ranges until their
/// list is on the queue, and while a fetch of pieces goes to the queue: a
/// fetch sent with the count at N ran behind sends 1..N and ahead of every
/// later one.
static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

/// The relay's last fetch of card copies' pieces on the graphics queue
/// ([`Host::relay_card_back`]): its fence, the value signalled behind it,
/// and the value the compute queue was last told to wait for
/// ([`Host::behind_fetch`]). Set and read with [`QUEUE_ORDER`] held.
struct FetchMark {
    fence: ID3D12Fence,
    value: u64,
    told: u64,
}
// SAFETY: a D3D12 fence (free-threaded).
unsafe impl Send for FetchMark {}
static RELAY_FETCH: Mutex<Option<FetchMark>> = Mutex::new(None);

/// Since the last frame-rate line, of the thread that lands flights
/// ([`late`]): landings, flights landed, microseconds it waited for the
/// card with nothing to land, microseconds it waited for fetches of card
/// copies' pieces, microseconds of landing in all.
static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line, with [`inflight_fetch`]: pieces merged
/// from the slots their flights fetched them to, their bytes, landings that
/// went the old way because a plan's pieces overflowed the slots, and
/// landings that fetched the old way (for any reason, overflow too).
static INFLIGHT_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// After a fetch the old way taken with the queue's count at `after`, for
/// plans whose highest send is `landed`: up to which send the notes of
/// sends to card copies may go (`crate::shadow::relay_fetched`).
///
/// Without [`inflight_fetch`] every later merge is of a later fetch, whose
/// count is `after` or more: notes up to `after` are of no use, as before.
/// With it, a flight still in the air, sent before the fetch, merges its
/// own slot with "fetched after" its own send, which may be below `after`:
/// it needs the notes of the sends between, or it takes the title's bytes
/// that went up in them for its shaders' writes and puts its older card
/// bytes over them. (Flights 5, 6, 7 in the air; 5 lands the old way with
/// the count at 7; a title byte went up in send 7 into a piece 6's shaders
/// write; 6 lands from its slot, which holds that byte from before send 7.)
/// So the mark goes only to the landed plans' highest send: every flight
/// still to land was sent after it, and every later fetch the old way
/// takes a count at least that high. (`CardInflight::brought` is another
/// matter: the card's bytes the fetch put in the CPU's side, not the
/// title's.)
pub(crate) fn fallback_fetched_mark(inflight: bool, after: u64, landed: Option<u64>) -> u64 {
    match (inflight, landed) {
        (false, _) => after,
        (true, Some(landed)) => landed.min(after),
        (true, None) => 0,
    }
}

/// The landed mark of [`CARD_FETCH`]'s tickets after ticket `k` landed: one
/// past `k` if that is ahead of `landed`, in wrapping order (tickets in the
/// air are always within 2^31 of the mark), else `landed`.
pub(crate) fn inflight_raise(landed: u32, k: u32) -> u32 {
    let next = k.wrapping_add(1);
    if (next.wrapping_sub(landed) as i32) > 0 { next } else { landed }
}

/// With [`inflight_fetch`], after a landing merged (either way): the tickets
/// these plans' fetches took are landed, and their slots may be written
/// over. Plans land in the line's order and tickets are taken in the
/// order the compares run (a UAV barrier opens every compare's list, and
/// two compares on different host queues are ordered by a wait, [`meet`]),
/// which is the line's, so every ticket of a plan in the air is ahead of
/// these.
///
/// The counter is never reset and wraps after 2^32 tickets: the mark is
/// raised in wrapping order ([`inflight_raise`]), and the slots are a power
/// of two, so `k % slots` runs on across the wrap. shortcut: ticket
/// 0xffff_ffff reads as [`INFLIGHT_NONE`]; a flagged piece that draws it
/// copies nothing and its landing goes the old way, once every 2^32.
fn inflight_tickets_landed(plans: &[&CardPlan]) {
    let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(work) = work.as_mut() else {
        return;
    };
    let dwords = (work.differs.2 / 4) as usize;
    let Some(inflight) = work.inflight.as_mut() else {
        return;
    };
    // SAFETY: the mapping of the tickets; these plans' fetches have run.
    let table = unsafe { std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords) };
    for plan in plans.iter().filter(|p| p.inflight) {
        for r in plan.ranges.iter().filter(|r| r.compared) {
            for p in 0..r.span.pieces {
                if let Some(&k) = table.get((r.at + p) as usize)
                    && k != INFLIGHT_NONE
                {
                    inflight.landed = inflight_raise(inflight.landed, k);
                }
            }
        }
    }
    // Every flight still to land was sent after these: what fetches the old
    // way brought up to them concerns none of them.
    if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
        inflight.brought.retain(|b| b.3 > last);
    }
}

/// Of the line's things in order (a flight: its host queue and the value
/// signalled on that queue's fence behind it; a write or a signal behind a
/// flight: `None`): how many, from the front, can be landed when the card
/// has reached `completed` on each queue's fence: everything ahead of the
/// first flight it has not run. A later flight never lands before an
/// earlier one, whichever queue each ran on, and what follows a flight (its
/// bottom-of-pipe writes, signals) never before the flight.
fn landable(line: &[Option<(usize, u64)>], completed: [u64; 2]) -> usize {
    line.iter().position(|f| f.is_some_and(|(q, f)| f > completed[q])).unwrap_or(line.len())
}

/// For one plan of copies in the card's memory, with [`late`]: `flags`
/// holds, for every piece of every range of the plan, the copy, the
/// piece's number in the copy and whether the compare flagged it there (or
/// did not run). The pieces to fetch, under whichever range: all of them
/// flagged under any. Two ranges of a plan may hold parts of the same
/// 64 KiB piece; the compare hashes the whole piece for each and stores
/// the hash, so the second of them may find it stored already and not
/// flag it.
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> std::collections::HashSet<(usize, u32)> {
    flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect()
}

/// The most host lists in the air before the submitting thread waits for
/// fewer (128 stopped the submitting thread twice a frame for 92-103 ms in
/// all while the card stood idle 64-113 ms a frame, in three runs;
/// 32 settled the flights three times a
/// frame in one run and 64 still 1.3-1.7 times in another, with 12,919 tables
/// asked and none refused; watch "tables asked, N refused"): their dynamic
/// descriptor slots, upload
/// memory and scratch chunks are held until then, and a frame's lists held
/// all at once ran the slots out before.
const LATE_MOST: usize = 256;

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end).
type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

/// Per host copy, ranges (address, end) a submission's card copies wrote
/// from another host copy ([`refresh_late`]), and that copy: kept closed
/// to the copy's refreshes until the submission lands, with nothing put
/// back into title memory from them (the other copy's own flight puts the
/// same bytes there). Until then they count as that other copy's writes
/// in the air.
type Closed = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>, std::sync::Arc<crate::shadow::Shadow>);

/// A submission's [`Closed`] ranges, from its lists' notes, each once.
fn closed_ranges(runs: &[&HostList]) -> Vec<Closed> {
    // Indexed by the pair of copies, in first-seen order as the scan
    // this replaces left them: this runs after the send, under the
    // submission lock, so its cost delays the next submission.
    let mut out: Vec<Closed> = Vec::new();
    let mut at: FastMap<(usize, usize), usize> = FastMap::default();
    for list in runs {
        for (copy, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let range = (*address, *address + *len);
            let key = (std::sync::Arc::as_ptr(copy) as usize, std::sync::Arc::as_ptr(from) as usize);
            match at.get(&key) {
                Some(&i) => {
                    if !out[i].1.contains(&range) {
                        out[i].1.push(range);
                    }
                }
                None => {
                    at.insert(key, out.len());
                    out.push((copy.clone(), vec![range], from.clone()));
                }
            }
        }
    }
    out
}

/// What flights' [`Closed`] ranges add to the line: (address, end) and
/// (owner, address, end), the owner the copy the bytes came from.
fn closed_in_line(closed: &[Closed]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    closed
        .iter()
        .flat_map(|(_, ranges, from)| ranges.iter().map(move |&(a, b)| (std::sync::Arc::as_ptr(from) as usize, a, b)))
}

/// Adds ranges not already present, retaining a borrowed slice when no
/// new range is needed. The callback receives each duplicate in input order.
fn merge_release_ranges(
    into: &mut std::borrow::Cow<'_, [(usize, usize)]>,
    ranges: &[(usize, usize)],
    mut duplicate: impl FnMut((usize, usize)),
) {
    for &range in ranges {
        if into.contains(&range) {
            duplicate(range);
        } else {
            into.to_mut().push(range);
        }
    }
}

#[cfg(test)]
mod release_range_tests {
    use super::merge_release_ranges;
    use std::borrow::Cow;

    #[test]
    fn duplicate_ranges_keep_the_borrowed_slice() {
        let back = [(4, 8), (12, 16)];
        let closed = [(4, 8), (12, 16)];
        let mut merged = Cow::Borrowed(&back[..]);
        let mut duplicates = Vec::new();

        merge_release_ranges(&mut merged, &closed, |range| duplicates.push(range));

        assert!(matches!(merged, Cow::Borrowed(_)));
        assert_eq!(&*merged, &back);
        assert_eq!(duplicates, closed);
    }

    #[test]
    fn new_ranges_clone_only_when_the_merge_is_needed() {
        let back = [(4, 8), (12, 16)];
        let closed = [(4, 8), (20, 24)];
        let mut merged = Cow::Borrowed(&back[..]);
        let mut duplicates = Vec::new();

        merge_release_ranges(&mut merged, &closed, |range| duplicates.push(range));

        assert!(matches!(merged, Cow::Owned(_)));
        assert_eq!(&*merged, &[(4, 8), (12, 16), (20, 24)]);
        assert_eq!(duplicates, [(4, 8)]);
    }
}

/// A landed flight's declared ranges released: each declared range of a
/// copy once ([`crate::shadow::Shadow::copy_back_done`]), whether its
/// shaders write it (`back`), its card copies do ([`Closed`]), or both.
///
/// Each submission that declares a range counts once in the copy's
/// flights' counts, however it declares it (`writing` or `closing`, any
/// number of times). The landing released `back` and then each `Closed`
/// group: a range in both (a title buffer copy done on the card,
/// [`copy_late`], whose destination is also a piece of a refresh done on
/// the card, [`refresh_late`]) or in two groups was released twice, and
/// with another flight in the air holding it too, that flight's hold went
/// with it: the range open to refreshes (title bytes over what its
/// shaders write), its bytes taken again for a later snapshot, and with
/// nothing else declared the snapshot given back while that flight was
/// still to be compared with it.
///
/// The pages a flight's card copies wrote from another copy ([`Closed`])
/// keep that copy's bytes, and stay noted current, until the title writes
/// them: where the other copy's bytes were not the title's (bytes of it
/// the write watch did not flag, a merge left with title memory not
/// there), nothing takes the title's again.
///
/// With diagnostics, each range that is no longer held though a flight
/// still in the air declared it is said (`crate::shadow::RACE` 0), and
/// ranges that were released twice are counted (1) either way.
fn release(flight: &Flight) {
    // Borrow ranges in the common case; allocate only when ranges from
    // back and closed need to be merged for the same shadow.
    let mut all: Vec<(
        &std::sync::Arc<crate::shadow::Shadow>,
        std::borrow::Cow<'_, [(usize, usize)]>,
    )> = flight
        .back
        .iter()
        .map(|(shadow, ranges)| {
            (shadow, std::borrow::Cow::Borrowed(ranges.as_slice()))
        })
        .collect();
    for (shadow, ranges, _) in &flight.closed {
        match all.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some((_, list)) => {
                let number = flight.number;
                merge_release_ranges(list, ranges, |range| {
                    crate::shadow::race(1, || {
                        format!("flight {number}: {range:x?} both written and closed, or closed twice")
                    });
                });
            }
            None => all.push((shadow, std::borrow::Cow::Borrowed(ranges.as_slice()))),
        }
    }
    for (shadow, ranges) in &all {
        shadow.copy_back_done(ranges);
    }
    #[cfg(feature = "diagnostics")]
    {
        let open: Vec<(&std::sync::Arc<crate::shadow::Shadow>, (usize, usize))> = all
            .iter()
            .flat_map(|(shadow, ranges)| ranges.iter().map(move |&range| (*shadow, range)))
            .filter(|(shadow, range)| !shadow.holds(*range))
            .collect();
        if open.is_empty() {
            return;
        }
        let line = line();
        for (shadow, range) in open {
            let held = line.line.iter().find_map(|item| match item {
                Late::Run(f)
                    if f.back.iter().any(|(s, r)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range))
                        || f.closed.iter().any(|(s, r, _)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range)) =>
                {
                    Some(f.number)
                }
                _ => None,
            });
            if let Some(later) = held {
                let number = flight.number;
                crate::shadow::race(0, || format!("flight {number} released {range:x?}, which flight {later} in the air declared"));
            }
        }
    }
}

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
struct Sent {
    /// Its number among the submissions started.
    number: u64,
    /// The host queue its lists went to (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    /// Ranges its card copies wrote from other copies ([`Closed`]).
    closed: Vec<Closed>,
    /// Title memory ranges written by its texture read-backs on landing.
    backs: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes: address, what, bytes, and the value of
    /// its host queue's fence signalled behind the list that holds the
    /// write (at most `fence`: a list that ends at a write a queue may wait
    /// for ends a group of the submission's lists, [`Host::submit`]).
    writes: Vec<(usize, crate::queue::Written, usize, u64)>,
    /// What its lists touch, for the other host queue's work sent while
    /// it may run.
    touch: Option<Box<Touch>>,
    /// The marks of its lists of the layer's own (`crate::cardzones`).
    layers: Vec<crate::cardzones::Layer>,
    /// How its lists were sent (`crate::cardzones::sent_at`).
    sent_at: crate::cardzones::Sending,
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
struct Flight {
    number: u64,
    /// The host queue its lists run on (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    closed: Vec<Closed>,
    backs: Vec<(usize, usize)>,
    /// As [`Sent`]'s.
    touch: Option<Box<Touch>>,
    /// As [`Sent`]'s, landed with its lists.
    layers: Vec<crate::cardzones::Layer>,
    /// As [`Sent`]'s.
    sent_at: crate::cardzones::Sending,
}

/// What a submission's own work beside the title's commands did, for the
/// order between the host queues: the title textures its copies of
/// textures read back (`crate::copyback::behind`) took to a copy layout
/// and back (by host copy), and the host copies its fills on the card
/// read.
#[derive(Default)]
struct PreludeNotes {
    moves: Vec<usize>,
    read: Vec<usize>,
}

/// A texture as a submission uses it ([`Touch`]).
#[derive(Clone, Copy)]
struct TexUse {
    /// A list writes it ([`Named`]'s); else the lists only read it or
    /// state its layout.
    write: bool,
    /// The layer takes it to a copy layout and back behind the lists, for
    /// the copy of a texture read back (`crate::copyback::behind`): the
    /// one layout change that is not the title's.
    bracket: bool,
}

/// What a submission's lists and the layer's work in them touch, as far as
/// the layer tracks it: the textures they name and those the layer takes
/// to a copy layout, the ranges of host copies they bring up to date
/// and those their shaders and card copies write, what the layer's copies
/// on the card read, the copies of memory the GPU owns they name, the
/// copies their compare in the card's memory reads, the copies their fills
/// on the card read. What shaders read through views they pick from a heap
/// by a computed index is not in it.
#[derive(Default)]
struct Touch {
    textures: FastMap<usize, TexUse>,
    /// By host copy (its pointer): title address ranges, sorted and joined.
    reads: FastMap<usize, Vec<(usize, usize)>>,
    writes: FastMap<usize, Vec<(usize, usize)>>,
    /// What the layer's copies on the card read ([`HostList::card_constants`],
    /// the card copies of [`refresh_late`]).
    steps: FastMap<usize, Vec<(usize, usize)>>,
    /// Copies of memory the GPU owns and buffer objects the lists name
    /// (read or written: not told apart).
    held: FastSet<usize>,
    /// The host copies the compare in the card's memory reads.
    card: FastSet<usize>,
    /// The host copies the fills of [`fill_late`] read in the preludes.
    fills: FastSet<usize>,
    /// The value of its host queue's fence signalled last before its
    /// lists: its marks (the signals behind its groups,
    /// [`Host::send_groups`]) and its fence are above it, and no other
    /// signal of that queue lies between them ([`bracketed`]).
    from: u64,
}

impl Touch {
    /// Of the lists `runs` of a submission, with its compare `card` and
    /// what its own work did, `noted`; `from`, its host queue's fence value
    /// signalled last before its lists.
    fn of(runs: &[&HostList], card: Option<&CardPlan>, noted: &PreludeNotes, from: u64) -> Touch {
        use std::sync::Arc;
        let mut t = Touch { from, ..Touch::default() };
        let add = |to: &mut FastMap<usize, Vec<(usize, usize)>>, shadow: usize, from: usize, end: usize| {
            to.entry(shadow).or_default().push((from, end));
        };
        for list in runs {
            for (&key, n) in list.named.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).write |= n.write;
            }
            {
                let deferred = list.deferred();
                for step in &deferred.copies {
                    match step {
                        Step::Refresh(shadow, address, len, _) | Step::Exact(shadow, address, len, _) => {
                            add(&mut t.reads, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        Step::GpuWrite(shadow, address, len) => {
                            add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        _ => {}
                    }
                }
                for &key in deferred.copies_held.keys() {
                    t.held.insert(key);
                }
            }
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
            }
            for (shadow, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
                add(&mut t.steps, Arc::as_ptr(from) as usize, *address, *address + *len);
            }
            for &(shadow, from, end) in list.card_reads.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.steps, shadow, from, end);
            }
        }
        // The layer's own: a texture taken to a copy layout and back.
        for &key in &noted.moves {
            t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).bracket = true;
        }
        t.fills.extend(noted.read.iter().copied());
        if let Some(plan) = card {
            t.card.extend(plan.ranges.iter().map(|r| Arc::as_ptr(&r.shadow) as usize));
        }
        for ranges in t.reads.values_mut().chain(t.writes.values_mut()).chain(t.steps.values_mut()) {
            *ranges = crate::shadow::joined(std::mem::take(ranges));
        }
        t
    }

    /// Whether the submission names host copy `shadow` at all.
    fn names(&self, shadow: usize) -> bool {
        self.held.contains(&shadow)
            || self.reads.contains_key(&shadow)
            || self.writes.contains_key(&shadow)
            || self.steps.contains_key(&shadow)
            || self.card.contains(&shadow)
            || self.fills.contains(&shadow)
    }
}

/// What a submission and a flight of the other host queue the card may
/// still run share ([`meet`]).
#[derive(Default)]
struct Shared {
    /// The submission's work goes behind the flight.
    order: bool,
    /// Of that, a texture one of the two writes by a title command, and a
    /// range of a host copy one writes and the other touches: the pairs the
    /// title's own fences are to order between its queues.
    textures: bool,
    ranges: bool,
    /// Both name a copy of memory the GPU owns or a buffer object (reads
    /// and writes not told apart).
    held: bool,
}

/// Whether submission `a` must go behind flight `b` of the other host
/// queue, by what both touch as the layer tracks it (the rule is the same
/// either way round):
/// - a texture both name, one of the two writing it, or taking it to a
///   copy layout and back for a copy back (a layout change of the layer's
///   own on one queue may not meet a use on the other). A layout change a
///   barrier of the title's states is no reason: it stands on the host
///   where it stands on the console, and the title orders it against its
///   other queue's uses by its fences as it does there;
/// - a range of a host copy one writes and the other reads or writes;
/// - a host copy one writes that the other's layer copies on the card,
///   compare in the card's memory or fills on the card read;
/// - a fill of one over a copy the other's compare reads;
/// - two compares in the card's memory, whatever copies they read: the
///   fetch behind a compare takes its tickets on the card in the order the
///   lists run, and the landings count on that being the line's order
///   ([`inflight_tickets_landed`]).
///
/// Copies of memory the GPU owns and buffer objects both name are not a
/// reason: in a list the layer neither copies into them nor moves them
/// (its sends to them go ahead of a submission's lists, ordered by
/// [`Host::graphics_send`] and the compute queue's wait for the sends), so
/// what both do there is the title's commands, ordered by its fences as on
/// the console. They are counted.
fn meet(a: &Touch, b: &Touch) -> Shared {
    let mut s = Shared::default();
    for (k, u) in &a.textures {
        let Some(v) = b.textures.get(k) else { continue };
        if u.write || v.write {
            s.order = true;
            s.textures = true;
        } else if u.bracket || v.bracket {
            s.order = true;
        }
    }
    for (x, y) in [(a, b), (b, a)] {
        for (k, w) in &x.writes {
            if y.reads.get(k).is_some_and(|r| ranges_meet(r, w)) || y.writes.get(k).is_some_and(|r| ranges_meet(r, w)) {
                s.order = true;
                s.ranges = true;
            }
            if y.steps.get(k).is_some_and(|r| ranges_meet(r, w)) || y.card.contains(k) || y.fills.contains(k) {
                s.order = true;
            }
        }
        if x.fills.iter().any(|k| y.card.contains(k)) {
            s.order = true;
        }
    }
    if !a.card.is_empty() && !b.card.is_empty() {
        s.order = true;
    }
    s.held = a.held.iter().any(|k| b.names(*k)) || b.held.iter().any(|k| a.names(*k));
    s
}

/// The textures of submission `t` that the layer takes to a copy layout
/// and back for a copy back and that its lists do not write, which a
/// flight of the other host queue may read through a view picked from a
/// heap (which no [`Touch`] holds): each asks the wait for every flight of
/// the other queue. A texture the submission writes by the title's
/// commands is not asked about: the title orders its writes against every
/// read on its other queues by its fences. Nor is a layout change a
/// barrier of the title's states ([`meet`]). `newest` is the newest flight
/// of the other queue the submission is not behind yet: one that names the
/// texture is behind every flight before it on its queue, and [`meet`]
/// puts the submission behind it.
fn untold(t: &Touch, newest: &Touch) -> u32 {
    t.textures.iter().filter(|(k, u)| u.bracket && !u.write && !newest.textures.contains_key(*k)).count() as u32
}

/// The other way round from [`untold`]: the textures flight `f` of the
/// other host queue takes to a copy layout and back for a copy back that
/// submission `t`, sent after it, does not name, which `t`'s lists may
/// reach through a view picked from a heap: each asks the wait for all of
/// `f`. The copy back follows `f`'s last list, behind every mark of `f`'s
/// (the signals behind its groups, [`Host::send_groups`]), so a value wait
/// of the title's met at a mark of `f`'s puts `t` behind `f`'s lists up to
/// it and not behind the copy back. A texture `f` writes by the title's
/// commands is asked about only where the title's waits put `t` behind a
/// mark of `f`'s (`floor`, the fence value of `f`'s queue they put it
/// behind, [`Host::title_ordered`], above `f`'s `from`): the title orders a
/// use of it on its other queues behind the write by its fences, and a use
/// behind none of `f` would meet the write on the console. One `f` does
/// not write (a first copy into a buffer just asked for) is asked about
/// whatever the title's waits. A texture `t` names is [`meet`]'s.
fn bracketed(t: &Touch, f: &Touch, floor: u64) -> u32 {
    let into = floor > f.from;
    f.textures.iter().filter(|(k, u)| u.bracket && (into || !u.write) && !t.textures.contains_key(*k)).count() as u32
}

/// [`Host::graphics_lists`] and [`Host::compute_lists`]: submission `t` to
/// host queue `queue` against `flights` of the other queue, those above
/// the title's order (oldest first; `waited`: the other queue's fence value
/// `queue` was told to wait for so far; `floor`: the one the title's waits
/// put `t` behind, [`Host::title_ordered`]). The newest flight it shares
/// something with ([`meet`]; 0: none), and where [`untold`] found textures
/// the newest flight does not name or [`bracketed`] textures of a flight
/// `queue` is not behind yet, the newest such flight with what each found.
/// The pairs the title's waits leave unordered are counted.
fn across(
    queue: usize,
    t: &Touch,
    flights: &[(u64, Option<&Touch>)],
    waited: u64,
    floor: u64,
) -> (u64, Option<(u64, [u32; 2])>) {
    let mut shared = 0;
    let mut pairs = [0u64; 3];
    let (mut latest, mut found) = (0, [0u32; 2]);
    for &(fence, other) in flights {
        let Some(other) = other else {
            shared = fence;
            continue;
        };
        let s = meet(t, other);
        if s.order {
            shared = fence;
        }
        for (n, on) in pairs.iter_mut().zip([s.textures, s.ranges, s.held]) {
            *n += u64::from(on);
        }
        if fence > waited {
            let n = bracketed(t, other, floor);
            if n > 0 {
                latest = fence;
                found[1] += n;
            }
        }
    }
    crate::queues::unordered(queue, pairs);
    if let Some(&(fence, Some(newest))) = flights.last()
        && fence > waited
    {
        let n = untold(t, newest);
        if n > 0 {
            latest = fence;
            found[0] = n;
        }
    }
    (shared, (latest > 0).then_some((latest, found)))
}

/// Whether `ranges` (sorted and joined, of one host copy) meet any of
/// `other`'s.
fn ranges_meet(ranges: &[(usize, usize)], other: &[(usize, usize)]) -> bool {
    other.iter().any(|&(from, to)| touches(ranges, from, to))
}

/// One thing in the line of what waits for the card, in order. (A few
/// dozen in the line at most: the flights' size is not worth a box.)
#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    /// A bottom-of-pipe write of the flight before it: address, what,
    /// bytes, and the value of the flight's host queue fence from which the
    /// card has run everything before the write ([`Sent`]'s `writes`).
    Write(usize, crate::queue::Written, usize, u64),
    /// A fence (its address) signalled behind the flights before it.
    Signal(usize, u64),
}

struct Line {
    line: Vec<Late>,
    /// The title memory the flights' shaders and read-backs may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// `written` by owner (`Shadow` pointer, or `0` for read-backs), joined
    /// per owner so an aliased `Shadow` refresh sees writes of other copies.
    by_copy: Vec<(usize, usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of landed flights, with when they landed: reset and given
    /// back by the lander ([`lander`]), on no thread a settle or the frame
    /// waits for. Only the relay adds to it, once the card has run them.
    landed: Vec<(std::time::Instant, Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`late`]: the bottom-of-pipe writes of the flights being
    /// landed (taken out of `line`, not done yet), for [`late_met`].
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
}

// Bottom-of-pipe writes still in flight or being landed (labels, fence
// values: `Late::Write`) do not hold back a submission whose CPU-side
// reads touch them: 18-34 such writes are in the air each frame, and if
// one sits inside a range refreshed every submission (the frame heap,
// say) nearly every submission would wait; where they lie has not been
// looked at in a run.

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    by_copy: Vec::new(),
    lists: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: Vec::new(),
});
/// Told when a flight joins [`LINE`] or it is poked.
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
const WHY_SYNC: usize = 2;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..; 3, 9 and 11 unused);
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, another host copy).
static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Diagnostics, since the last frame-rate line: the settles for title
/// memory read with the relay: settles, flights in the air
/// when each began, flights still in the air when each ended, microseconds
/// waited, microseconds of the relay's waits for fetches of card copies'
/// pieces that ended meanwhile, settles that left nothing in the air (the
/// card had nothing of ours queued when the submission went on preparing).
/// Then the settles made for the sweep ([`SWEEP_SETTLE_MS`]) and their
/// microseconds. Then, of the settling submissions' steps, those before
/// the first that the flights block (which could be done while waiting),
/// and all of them.
#[cfg(feature = "diagnostics")]
static READ_SETTLES: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Diagnostics, since the last frame-rate line: the first step of a
/// settling submission that the flights block, by kind: a fill of upload
/// memory whose bytes only one host copy's shaders may write (so a copy on
/// the card, behind the flights, would read them as the fill does after
/// the settle), another fill, a title buffer copy, a read of ours, a
/// refresh of a copy over bytes another copy's shaders write, a step of
/// ours that may write title memory; then the bytes that step reads, and
/// the bytes of the declared shader writes it meets.
#[cfg(feature = "diagnostics")]
static READ_FIRST: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// Diagnostics: [`READ_FIRST`] for `step`, the first that the flights
/// block.
#[cfg(feature = "diagnostics")]
fn read_first(step: &Step, written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let (kind, from, len) = match step {
        &Step::Fill(_, src, len, _) => {
            let only = crate::shadow::find(src as u64, len as u64).is_some_and(|c| {
                let owner = std::sync::Arc::as_ptr(&c) as usize;
                by_copy.iter().filter(|&&(_, a, b)| a < src + len && src < b).all(|&(o, _, _)| o == owner)
            });
            (if only { 0 } else { 1 }, src, len)
        }
        &Step::Copy(_, src, len, _) => (2, src, len),
        &Step::HostRead(src, len, _) => (3, src, len),
        &Step::Refresh(_, at, len, _) => (4, at, len),
        &Step::Exact(_, at, len, _) => (4, at, len),
        _ => (5, 0, 0),
    };
    READ_FIRST[kind].fetch_add(1, Ordering::Relaxed);
    READ_FIRST[6].fetch_add(len as u64, Ordering::Relaxed);
    let met: usize = written.iter().filter(|r| r.0 < from + len && from < r.1).map(|r| r.1 - r.0).sum();
    READ_FIRST[7].fetch_add(met as u64, Ordering::Relaxed);
}

/// Diagnostics: a settle for title memory read under way ([`READ_SETTLES`]).
#[cfg(feature = "diagnostics")]
struct ReadSettle {
    started: std::time::Instant,
    fetching: u64,
}

#[cfg(feature = "diagnostics")]
impl ReadSettle {
    fn flying() -> u64 {
        line().line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64
    }

    fn begin(runs: &[&HostList]) -> Self {
        READ_SETTLES[1].fetch_add(Self::flying(), Ordering::Relaxed);
        let (written, by_copy) = {
            let line = line();
            (line.written.clone(), line.by_copy.clone())
        };
        let (mut before, mut total) = (None, 0u64);
        for list in runs {
            for step in &list.deferred().copies {
                if before.is_none() && blocked_by_steps(&written, &by_copy, std::iter::once(step)).is_some() {
                    before = Some(total);
                    read_first(step, &written, &by_copy);
                }
                total += 1;
            }
        }
        READ_SETTLES[8].fetch_add(before.unwrap_or(total), Ordering::Relaxed);
        READ_SETTLES[9].fetch_add(total, Ordering::Relaxed);
        ReadSettle {
            started: std::time::Instant::now(),
            fetching: RELAY_STATS[3].load(Ordering::Relaxed),
        }
    }

    fn end(self) {
        let left = Self::flying();
        READ_SETTLES[0].fetch_add(1, Ordering::Relaxed);
        READ_SETTLES[2].fetch_add(left, Ordering::Relaxed);
        READ_SETTLES[3].fetch_add(self.started.elapsed().as_micros() as u64, Ordering::Relaxed);
        READ_SETTLES[4].fetch_add(RELAY_STATS[3].load(Ordering::Relaxed).saturating_sub(self.fetching), Ordering::Relaxed);
        READ_SETTLES[5].fetch_add(u64::from(left == 0), Ordering::Relaxed);
    }
}

/// With the present sent ahead ([`late`]): at least this many
/// milliseconds between the settles made so that the sweep finds nothing
/// in the air. Each settles every flight, with the card's work and the
/// copy-back still to wait for: one run (3.6 frames a second) made 0.2 a
/// frame, 15 ms a frame of waiting. A longer time keeps idle host objects
/// (copies of windows) that long before they are let go.
const SWEEP_SETTLE_MS: u64 = 5000;

/// What the flights in the air may write ([`Line`]'s `written` and
/// `by_copy`) as they were last changed, written under the line's lock
/// ([`in_air_changed`]): the recording threads ask at every constant view,
/// and do not wait for the line or for each other.
#[allow(clippy::type_complexity)]
static IN_AIR: std::sync::RwLock<(Vec<(usize, usize)>, Vec<(usize, usize, usize)>)> =
    std::sync::RwLock::new((Vec::new(), Vec::new()));

/// The line's `written` and `by_copy` are these now.
fn in_air_changed(written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let mut now = IN_AIR.write().unwrap_or_else(|e| e.into_inner());
    now.0.clear();
    now.0.extend_from_slice(written);
    now.1.clear();
    now.1.extend_from_slice(by_copy);
}

/// Whether title memory `[from, to)` lies in what flights in the air may
/// write (with [`late`]).
pub(crate) fn flights_write(from: usize, to: usize) -> bool {
    touches(&IN_AIR.read().unwrap_or_else(|e| e.into_inner()).0, from, to)
}

/// Whether what flights in the air may write of title memory `[from, to)`
/// is all written through the host copy `copy` (its shaders write that
/// copy's buffer; a texture read-back, or another copy over the same bytes,
/// lands in title memory only, so `copy`'s card side would not hold it).
pub(crate) fn flights_write_only(copy: &crate::shadow::Shadow, from: usize, to: usize) -> bool {
    let owner = copy as *const crate::shadow::Shadow as usize;
    let now = IN_AIR.read().unwrap_or_else(|e| e.into_inner());
    now.1
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .all(|&(o, _, _)| o == owner)
}

/// Whether a fill of upload memory (`Step::Fill`: a table's or a root
/// constant buffer view in the list's scratch memory) that reads bytes a
/// flight's shaders write is done on the card instead of settling the
/// submission (with the relay's exact mode).
///
/// When the submission is planned ([`plan_card_order`]): if only one host
/// copy's shaders write those bytes, no bottom-of-pipe write lands in them,
/// the list's scratch is in a GPU upload heap, and no list of the
/// submission before this one declares a write of those bytes, then at its
/// turn the copy's range is refreshed (around what the shaders write) and
/// the card copies the bytes from the copy's buffer into the scratch in the
/// list's prelude, behind the flights (on the same host queue by its
/// order, on the other by a wait, [`meet`]), as
/// [`HostList::card_constants`] does for what it sees at recording. A fill where that cannot be done
/// (or whose copy the title wrote under the flights' writes, found after
/// the submission's write-watch asking: [`recheck_plan`]) is done on the
/// CPU at its turn as before, the flights it meets waited for just before
/// its list's steps: the lists before it are prepared meanwhile, and by
/// then those flights have often landed. (The first form of the switch
/// waited at the fill itself, with its list's steps held, which a landing
/// that needs the same list's steps could not get past.)
///
/// Two runs: 2.0 and 1.0 settles for title memory read a frame began at
/// such a fill. A third (with the first form of the switch, which waited at
/// the fill itself where it could not copy on the card): the fill settles
/// were gone, and the fills' line counted none met at their turn: the
/// only way that line counts nothing is that by then the flights they met
/// at the start of the submission had landed, so the fills were done on
/// the CPU, after the landing, with the right bytes.
/// The line now also counts the fills that met flights' writes when their
/// submission began.
pub(crate) fn fill_late() -> bool {
    late()
}

/// Since the last frame-rate line, with [`fill_late`]: fills done on the
/// card, waits before a list for its fills' flights and their time
/// (microseconds), fills that met a flight's writes when their submission
/// began; the bytes the card copied, and the preludes that did.
static FILL_LATE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Since the last frame-rate line: tables' constant views in the fed
/// graphics heap read where they are, in the heap view
/// (`crate::draw`'s `table_constants`).
pub(crate) static CONSTANTS_IN_PLACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Constant views whose bytes are in a buffer on the card
/// (`crate::draw` `table_constants`, `root_view`). Tables' views of what
/// flights write: bound where they are, copied for not lying on 256 bytes,
/// copied for the view's room; the same three of memory the GPU owns; root
/// views of memory the GPU owns not on 256 bytes, copied; of the tables'
/// views not on 256 bytes, those whose title address is on 256 bytes and
/// those inside a piece (`crate::pieces`); of the latter, those filled on
/// the CPU from the piece's system copy (`crate::draw` `piece_constants`;
/// not copied, so in neither count of copies), and those still copied on
/// the card: of a piece a program was declared to write, with no scratch
/// memory.
pub(crate) static CARD_CONSTANTS: [std::sync::atomic::AtomicU64; 12] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 12];

/// Whether a title buffer copy (`Step::Copy`) whose source bytes a
/// flight's shaders write is done on the card in queue order instead of
/// settling the submission (with the relay's exact mode).
///
/// At submission, if the flights' writes the copy's source meets are all
/// one host copy's (the source's own), the destination is a host copy too,
/// no flight writes the destination, and no other step of the submission
/// reads or writes the destination's bytes in title memory (or through
/// another copy): the source copy's range is brought up to date (around
/// what the flights' shaders write, as any refresh), the destination
/// copy's range too, and that range is declared written by this
/// submission, as a shader's write is. In the list's prelude the card then
/// copies the bytes from the source copy into the destination copy, behind
/// the flights (on the same host queue by its order, on the other by a
/// wait, [`meet`]). Title memory at the destination is not
/// written now: the flight's landing puts the bytes there, as for any
/// shader write, before anything that tells the title its work is done.
///
/// What could read the destination's stale title bytes meanwhile: our
/// refreshes of that copy (they leave declared ranges alone), of other
/// copies over those bytes and other steps reading them (they meet this
/// flight's declared write and wait for it, as for any shader write); the
/// title's CPU (the copy is GPU work: only after the fence, which waits for
/// the landing). Anything else keeps the old way: the submission settles
/// before its steps.
///
/// One run: 1.0 settle a frame began at such a copy (0.34 MB read on
/// average), each draining all flights in the air.
pub(crate) fn copy_late() -> bool {
    late()
}

/// Whether a refresh of a host copy over bytes another copy's shaders
/// write in a flight (`Step::Refresh`, the settle "a refresh of a copy over
/// bytes another copy's shaders write") is done without settling
/// (with the relay's exact mode).
///
/// The bytes the other copy's shaders write are closed to this copy's
/// refreshes ([`Closed`]: declared as this submission's, with nothing put
/// back from them when it lands), the refresh is done around them, and
/// ahead of the submission's lists the card copies them from that copy into
/// this one, behind the flights (on the same host queue by its order, on
/// the other by a wait, [`meet`]): on the card this copy
/// holds what the flight wrote, as it would after a settle. Where each such
/// byte is written by one other copy's flights and by none of this copy's
/// (in the air or in this submission), in any host copy but one in title
/// memory itself: one in the card's memory (its CPU side keeps what it had
/// there) or a window the card reads where the CPU writes it (in the PC's
/// memory, or mapped from the card's: in one run every such refresh was of a
/// 4 MiB window over 8-64-byte writes of other copies).
///
/// Exact: the copy's bytes there are the writing flight's, as after the
/// settle. Until this submission lands they stay closed, so no refresh puts
/// title memory's older bytes over them while its lists may read them, and
/// later submissions find them as the other copy's writes in the air (a
/// refresh of this copy over them is planned the same way again, or
/// settles; title memory read there waits for this flight). Nothing is put
/// back into title memory from them: the other copy's own flight landed
/// first and put the same bytes there, and a write of the title's CPU
/// there after that flight's fence is not overwritten. When this flight
/// lands the bytes open, title memory having changed there since the copy
/// took it, and the next refresh takes them.
///
/// Not chosen: refreshing around those bytes with no card copy, letting the
/// landing bring them. This submission's lists would read the copy's old
/// bytes there, not the flight's: inexact wherever they read them.
///
/// One run: 0.8 settle a frame began at such a refresh; another: 1.2, none taken
/// to the card while only copies in the card's memory were.
pub(crate) fn refresh_late() -> bool {
    late()
}

/// A copy between host copies on the card, ahead of a submission's lists:
/// from `src`'s buffer at `from` into `dst`'s at `to`, `len` bytes. Ahead
/// of all the lists, as the title buffer copies done on the CPU and the
/// refreshes are (their bytes go up before the lists).
struct CardCopy {
    src: std::sync::Arc<crate::shadow::Shadow>,
    from: u64,
    dst: std::sync::Arc<crate::shadow::Shadow>,
    to: u64,
    len: u64,
}

/// What a submission does on the card for a step instead of settling
/// ([`copy_late`], [`refresh_late`]), by the step's address.
enum Planned {
    /// A title buffer copy: from this copy into that one; its source
    /// (address, bytes); and other copies that hold destination bytes the
    /// submission refreshes, with the destination bytes each holds
    /// (address, end), copied into from the source too.
    Copy(
        std::sync::Arc<crate::shadow::Shadow>,
        std::sync::Arc<crate::shadow::Shadow>,
        usize,
        usize,
        Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    ),
    /// A refresh: these ranges (address, end) from these copies after it.
    Refresh(Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>),
    /// A fill of upload memory ([`fill_late`]): from this copy (at this
    /// offset) into this scratch chunk (at that offset); its list in the
    /// submission and the title bytes it reads (from, to).
    Fill(std::sync::Arc<crate::shadow::Shadow>, ID3D12Resource, u64, u64, usize, usize, usize),
    /// A fill of upload memory ([`fill_late`]) that is done on the CPU as
    /// before, once the flights that write `[from, to)` have landed: they
    /// are waited for before the steps of its list (the list's index in
    /// the submission, from, to), not before the submission's.
    Wait(usize, usize, usize),
}

thread_local! {
    /// The card copies of the submission the thread prepares, sent in a
    /// list of their own right behind the send-up of host copies' changes
    /// and ahead of the submission's lists ([`Host::card_before`]).
    static CARD_COPIES: std::cell::RefCell<Vec<CardCopy>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The submitting thread's plan for the submission it prepares.
    static PLANNED: std::cell::RefCell<FastMap<usize, Planned>> =
        std::cell::RefCell::new(FastMap::default());
}

/// Whether the submission's plan takes `step` to the card.
fn planned(step: &Step) -> bool {
    PLANNED.with(|p| {
        let p = p.borrow();
        !p.is_empty() && p.contains_key(&(step as *const Step as usize))
    })
}

/// Since the last frame-rate line: title buffer copies done on the card
/// ([`copy_late`]), and their bytes; such copies left to the settle;
/// refreshes followed by card copies ([`refresh_late`]), and the bytes;
/// such refreshes left to the settle; steps taken off the plan after the
/// asking ([`recheck_plan`]), and the waits that made (microseconds); card
/// copies of a title buffer copy's bytes into other copies over its
/// destination; refreshes so followed of copies not in the card's memory.
static CARD_ORDER: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Since the last frame-rate line, [`recheck_plan`]: steps taken off the
/// plan by kind (a title buffer copy, a refresh, a fill) and why their
/// source counted as written under the flights' writes (`Shadow::stale_why`:
/// the memory not write-watched, the asking not covering it, a page of it
/// written since the copy took it), at `kind * 3 + why`.
static RECHECK: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

/// Before a submission sent ahead is checked against the flights: which of
/// its steps the card can do in queue order instead ([`copy_late`],
/// [`refresh_late`]); and, with [`fill_late`], counts its fills that meet
/// a flight's writes now.
fn plan_card_order(runs: &[&HostList]) {
    let _zone = larp_tracy::zone!("plan_card_order");
    use std::sync::Arc;
    PLANNED.with(|p| p.borrow_mut().clear());
    CARD_COPIES.with(|c| c.borrow_mut().clear());
    if !(copy_late() || refresh_late() || fill_late()) {
        return;
    }
    // The card copies go in a list of the card's own work.
    let card = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let (written, by_copy, owners) = {
        let line = line();
        if line.written.is_empty() {
            return;
        }
        let mut owners: Vec<(usize, Arc<crate::shadow::Shadow>)> = Vec::new();
        let mut seen: FastSet<usize> = FastSet::default();
        for item in &line.line {
            if let Late::Run(flight) = item {
                // (Closed ranges count as the copy's they came from.)
                for shadow in flight.back.iter().map(|(s, _)| s).chain(flight.closed.iter().map(|(_, _, from)| from)) {
                    let key = Arc::as_ptr(shadow) as usize;
                    if seen.insert(key) {
                        owners.push((key, shadow.clone()));
                    }
                }
            }
        }
        (line.written.clone(), line.by_copy.clone(), owners)
    };
    let any_written = |from: usize, to: usize| touches(&written, from, to);
    // The steps, one list after another: (list, step address, kind, the
    // title bytes it touches, the copy it names). Kinds: 0 copy (and its
    // source second), 1 fill, 2 refresh, 3 other reads, 4 shader writes,
    // 5 a step that may write title memory anywhere.
    struct Item {
        list: usize,
        at: usize,
        kind: u8,
        from: usize,
        to: usize,
        src: usize,
        shadow: Option<Arc<crate::shadow::Shadow>>,
        /// The flights write the bytes `[from, to)` (kinds 0 and 1, the
        /// only ones asked), and for a copy also its source's bytes:
        /// worked out once here, where the passes below asked
        /// `any_written` for the same step up to three times (the fill
        /// count, the step's own branch, and every copy's scan of the
        /// steps over its destination).
        written: bool,
        src_written: bool,
    }
    let mut items: Vec<Item> = Vec::new();
    // A step that may write title memory anywhere settles the submission
    // whatever is planned: noted as the steps are gathered, so the
    // indexes below are not built for a submission that cannot be
    // planned at all.
    let mut any_run = false;
    for (i, list) in runs.iter().enumerate() {
        for step in &list.deferred().copies {
            let at = step as *const Step as usize;
            let item = |kind, from, len, src, shadow| Item {
                list: i,
                at,
                kind,
                from,
                to: from + len,
                src,
                shadow,
                written: matches!(kind, 0 | 1) && any_written(from, from + len),
                src_written: kind == 0 && any_written(src, src + len),
            };
            items.push(match step {
                &Step::Copy(dst, src, len, _) => item(0, dst, len, src, None),
                &Step::Fill(dst, src, len, _) => item(1, src, len, dst, None),
                Step::Refresh(shadow, address, len, _) => item(2, *address, *len, 0, Some(shadow.clone())),
                Step::Exact(shadow, address, len, _) => item(3, *address, *len, 0, Some(shadow.clone())),
                &Step::HostRead(src, len, _) => item(3, src, len, 0, None),
                Step::GpuWrite(shadow, address, len) => item(4, *address, *len, 0, Some(shadow.clone())),
                Step::Run(_) => {
                    any_run = true;
                    item(5, 0, 0, 0, None)
                }
                Step::Host(_) => continue,
            });
        }
    }
    if any_run {
        return;
    }
    // The ranges each copy's shaders write in this submission (`GpuWrite`
    // steps), by copy, as (list, from, to): asked for each fill and each
    // refresh below, where a search of all the steps cost 1.9% of the
    // submitting thread (a run's profile, `plan_card_order`'s `any`).
    let mut gpu_writes: FastMap<usize, Vec<(usize, usize, usize)>> = FastMap::default();
    for t in items.iter().filter(|t| t.kind == 4) {
        if let Some(c) = &t.shadow {
            gpu_writes.entry(Arc::as_ptr(c) as usize).or_default().push((t.list, t.from, t.to));
        }
    }
    let shaders_write = |copy: usize, before_list: usize, from: usize, to: usize| {
        gpu_writes.get(&copy).is_some_and(|w| w.iter().any(|&(l, a, b)| l < before_list && a < to && from < b))
    };
    if fill_late() {
        let met = items.iter().filter(|t| t.kind == 1 && t.written).count();
        FILL_LATE[3].fetch_add(met as u64, Ordering::Relaxed);
    }
    let one_owner = |from: usize, to: usize| -> Option<usize> {
        let mut owners = by_copy.iter().filter(|&&(_, a, b)| a < to && from < b).map(|&(o, _, _)| o);
        let first = owners.next()?;
        owners.all(|o| o == first).then_some(first)
    };
    // (Not the fed heap: the layer puts no copy of its own into it.)
    let usable = |c: &crate::shadow::Shadow, from: usize, len: usize| {
        !c.writes_stay() && c.offset_in(from as u64).is_some() && c.left(from as u64) >= len as u64
    };
    let key = |c: &Arc<crate::shadow::Shadow>| Arc::as_ptr(c) as usize;
    // Reuse `PLANNED`'s allocation (cleared at the top of `plan_card_order`).
    let mut plan: FastMap<usize, Planned> = PLANNED.with(|p| std::mem::take(&mut *p.borrow_mut()));
    // The buffers the card copies read and write: one list does them all,
    // and a buffer is not both (each stays in one state there).
    let mut reads: Vec<usize> = Vec::new();
    let mut writes: Vec<usize> = Vec::new();
    fn take(reads: &mut Vec<usize>, writes: &mut Vec<usize>, from: &[usize], to: usize) -> bool {
        if from.iter().any(|f| writes.contains(f) || *f == to) || reads.contains(&to) {
            return false;
        }
        reads.extend(from.iter().copied());
        writes.push(to);
        true
    }
    for (n, t) in items.iter().enumerate() {
        match t.kind {
            1 if fill_late() => {
                let (src, len, dst) = (t.from, t.to - t.from, t.src);
                if !t.written {
                    continue;
                }
                if let Some(owner) = one_owner(src, src + len)
                    && let Some(shadow) = crate::shadow::find(src as u64, len as u64)
                    && key(&shadow) == owner
                    && usable(&shadow, src, len)
                    && let Some(from) = shadow.offset_in(src as u64)
                    && let Some((chunk, at)) = runs[t.list].fill_chunk(dst, len)
                    // The prelude runs after the submission's lists before
                    // this one: none of them may write the bytes (the fill
                    // on the CPU takes them as they were before all lists).
                    && !shaders_write(owner, t.list, src, src + len)
                {
                    plan.insert(t.at, Planned::Fill(shadow, chunk, at, from, t.list, src, src + len));
                } else {
                    plan.insert(t.at, Planned::Wait(t.list, src, src + len));
                }
            }
            0 if copy_late() && card => {
                let (dst, src, len) = (t.from, t.src, t.to - t.from);
                if !t.src_written && !t.written {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    if t.written {
                        return Err("flights write its destination");
                    }
                    let source = crate::shadow::find(src as u64, len as u64).ok_or("no host copy of its source")?;
                    let dest = crate::shadow::find(dst as u64, len as u64).ok_or("no host copy of its destination")?;
                    if !usable(&source, src, len) || !usable(&dest, dst, len) || key(&source) == key(&dest) {
                        return Err("the fed heap's copy, too short, or the same copy");
                    }
                    if by_copy.iter().any(|&(o, a, b)| a < src + len && src < b && o != key(&source)) {
                        return Err("another copy's shaders write its source");
                    }
                    // The other steps over the destination's bytes. One before
                    // the copy that reads them reads title memory as it was
                    // before the copy, as on the CPU (title memory is not
                    // written now). A refresh after it of another copy that
                    // holds them gets them from the source on the card too
                    // (the copy on the CPU would have put them into title
                    // memory before that refresh read it); anything else
                    // after it that reads them, and anything that writes
                    // them, keeps the settle.
                    let mut extra: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                    for (m, u) in items.iter().enumerate() {
                        if m == n {
                            continue;
                        }
                        if m > n && u.kind == 0 && u.src < dst + len && dst < u.src + (u.to - u.from) {
                            return Err("another title buffer copy after it reads its destination");
                        }
                        if !(u.from < dst + len && dst < u.to) {
                            continue;
                        }
                        match (u.kind, &u.shadow) {
                            (2 | 4, Some(c)) if key(c) == key(&dest) => {}
                            // (Not a fill the plan may take to the card: that
                            // reads a copy's buffer after the card copies.)
                            (1, _) if m < n && !(fill_late() && u.written) => {}
                            (2 | 3, _) if m < n => {}
                            (2, Some(c)) => {
                                if key(c) == key(&source) {
                                    return Err("its source's copy holds its destination's bytes");
                                }
                                if extra.iter().any(|e| key(&e.0) == key(c)) {
                                    continue;
                                }
                                // All the destination's bytes the copy holds.
                                let (start, n) = c.span();
                                let (a, b) = (dst.max(start as usize), (dst + len).min((start + n) as usize));
                                if a >= b || !usable(c, a, b - a) {
                                    return Err("another copy over its destination is the fed heap's, or too short");
                                }
                                extra.push((c.clone(), a, b));
                            }
                            (4, _) => return Err("another copy's shaders write its destination in this submission"),
                            (0, _) => return Err("another title buffer copy writes its destination"),
                            (1, _) => return Err("a fill after it reads its destination"),
                            (3, _) => return Err("a texture, a read on the CPU or an exact refresh after it reads its destination"),
                            _ => return Err("another step of the submission touches its destination"),
                        }
                    }
                    // One list does the card copies: the source is read
                    // there, each destination written, none both.
                    let tos: Vec<usize> = std::iter::once(key(&dest)).chain(extra.iter().map(|e| key(&e.0))).collect();
                    if tos.iter().any(|&to| to == key(&source) || reads.contains(&to)) || writes.contains(&key(&source)) {
                        return Err("its copies meet another card copy of the list");
                    }
                    for &to in &tos {
                        take(&mut reads, &mut writes, &[key(&source)], to);
                    }
                    Ok(Planned::Copy(source, dest, src, len, extra))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_copy(runs[t.list], dst, src, len, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            2 if refresh_late() && card => {
                let Some(copy) = &t.shadow else { continue };
                let (from, to) = (t.from, t.to);
                let mine = key(copy);
                if !touches_other(&written, &by_copy, mine, from, to) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    // Any host copy: in the card's memory (the CPU's side
                    // stays as the refresh leaves it), or one the card reads
                    // where the CPU writes it (a window in the PC's memory or
                    // mapped from the card's): either way the bytes are
                    // closed to its refreshes until this flight lands, so the
                    // CPU writes nothing there that the card copy wrote.
                    let mut pieces = Vec::new();
                    let mut sources = Vec::new();
                    for &(o, a, b) in by_copy.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                        let (a, b) = (a.max(from), b.min(to));
                        if o == 0 {
                            return Err("a read-back writes those bytes");
                        }
                        if by_copy.iter().any(|&(p, c, d)| p != o && c < b && a < d) {
                            return Err("two copies' shaders write the same bytes");
                        }
                        let source = owners.iter().find(|w| w.0 == o).map(|w| w.1.clone()).ok_or("the writing flight is being landed")?;
                        if !usable(&source, a, b - a) || !usable(copy, a, b - a) {
                            return Err("the fed heap's copy, or too short");
                        }
                        if shaders_write(mine, usize::MAX, a, b) {
                            return Err("its own shaders write those bytes in this submission");
                        }
                        sources.push(o);
                        pieces.push((source, a, b));
                    }
                    if !take(&mut reads, &mut writes, &sources, mine) {
                        return Err("its copies meet another card copy of the list");
                    }
                    Ok(Planned::Refresh(pieces))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_refresh(copy, from, to, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[5].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
    PLANNED.with(|p| *p.borrow_mut() = plan);
}

/// After the submission's write-watch asking: takes off the plan
/// ([`plan_card_order`]) each step whose source copy the title wrote under
/// the flights' declared writes since the copy took it
/// (`Shadow::stale_why`): on the card that copy holds older bytes
/// there than title memory where the flights' shaders write nothing, and
/// the card would copy those. A fill so taken off is done on the CPU once
/// its flights have landed (`Planned::Wait`); whether a copy or a refresh
/// was taken off (the submission may then be blocked).
fn recheck_plan() -> bool {
    // Whether the source piece `[a, a + n)` of `w` still holds bytes the
    // title changed after the copy took them (`kind`: 0 a copy, 1 a
    // refresh, 2 a fill; counted in `RECHECK`).
    let stale = |w: &crate::shadow::Shadow, a: usize, n: usize, kind: usize| -> bool {
        let Some(why) = w.stale_why(a, n) else {
            return false;
        };
        RECHECK[kind * 3 + why].fetch_add(1, Ordering::Relaxed);
        true
    };
    PLANNED.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.len();
        let mut waits = Vec::new();
        p.retain(|at, planned| match planned {
            Planned::Copy(source, _, src, len, _) => !stale(source, *src, *len, 0),
            &mut Planned::Fill(ref shadow, _, _, _, list, from, to) => {
                if stale(shadow, from, to - from, 2) {
                    // On the CPU after all, once its flights have landed.
                    waits.push((*at, Planned::Wait(list, from, to)));
                    return false;
                }
                true
            }
            // Each piece looked at (and counted), not only up to the first
            // stale one.
            Planned::Refresh(pieces) => !pieces.iter().fold(false, |any, (w, a, b)| stale(w, *a, b - a, 1) || any),
            Planned::Wait(..) => true,
        });
        let dropped = before - p.len();
        CARD_ORDER[6].fetch_add(dropped as u64, Ordering::Relaxed);
        p.extend(waits);
        before > p.len()
    })
}

/// Diagnostics: a title buffer copy whose bytes flights write, said for
/// the first 24 (destination, source, bytes): the copies on both sides,
/// whose writes it meets, the pipelines its list binds, and why it is not
/// done on the card if it is not.
#[cfg(feature = "diagnostics")]
fn say_blocked_copy(list: &HostList, dst: usize, src: usize, len: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(dst, src, len)) {
            return;
        }
        said.push((dst, src, len));
    }
    let span = |at: usize| crate::shadow::find(at as u64, len as u64).map(|c| {
        let (a, n) = c.span();
        format!("{a:#x}+{n:#x}{}", if c.carded() { " on the card" } else { "" })
    });
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < src + len && src < b || a < dst + len && dst < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    let pipelines: Vec<String> = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).iter().take(4).cloned().collect();
    tracing::debug!(
        dst = format_args!("{dst:#x}"),
        src = format_args!("{src:#x}"),
        len,
        source = ?span(src),
        destination = ?span(dst),
        met = ?met,
        pipelines = ?pipelines,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a title buffer copy reads or writes bytes flights' shaders write (the first 24)"
    );
}

/// Diagnostics: as [`say_blocked_copy`], for a refresh over bytes another
/// copy's shaders write (the first 24 copies and ranges).
#[cfg(feature = "diagnostics")]
fn say_blocked_refresh(copy: &crate::shadow::Shadow, from: usize, to: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());
    let (start, n) = copy.span();
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(start, from, to)) {
            return;
        }
        said.push((start, from, to));
    }
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    tracing::debug!(
        copy = format_args!("{start:#x}+{n:#x}{}", if copy.carded() { " on the card" } else { "" }),
        id = format_args!("{:#x}", copy as *const _ as usize),
        range = format_args!("{from:#x}..{to:#x}"),
        met = ?met,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a refresh meets bytes another copy's shaders write (the first 24)"
    );
}

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// Whether `[from, to)` of `copy` overlaps an in-flight write belonging to
/// another host copy or to a read-back (`owner == 0`).
fn touches_other(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    copy: usize,
    from: usize,
    to: usize,
) -> bool {
    touches(written, from, to)
        && by_copy
            .iter()
            .any(|&(owner, a, b)| owner != copy && a < to && b > from)
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// `(owner, from, to)` ranges joined per `owner` where they overlap or touch.
fn join_copy_ranges(
    ranges: &mut Vec<(usize, usize, usize)>,
    more: impl IntoIterator<Item = (usize, usize, usize)>,
) {
    ranges.extend(more.into_iter().filter(|r| r.1 < r.2));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(ranges.len());
    for &(owner, from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if last.0 == owner && from <= last.2 => last.2 = last.2.max(to),
            _ => out.push((owner, from, to)),
        }
    }
    *ranges = out;
}

/// Whether anything is in the air.
fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures, or
/// another host copy over the same bytes) and runs steps of ours that may
/// read or write it anywhere; what the flights write is not there yet.
fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let _zone = larp_tracy::zone!("late_blocked");
    let (written, by_copy) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), line.by_copy.clone())
    };
    blocked_by(&written, &by_copy, runs, true)
}

/// [`blocked_by`] over one slice of steps against `written` (joined) and
/// `by_copy` (per owner): `(reason,
/// read_stat)`, with `WHY_RUN` taking precedence over an earlier `WHY_READ`.
/// Merges #191 (aliased refreshes, read-backs, late writes) and #207
/// (`Step::HostRead`, run-first ordering).
fn blocked_by_steps<'a>(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    steps: impl IntoIterator<Item = &'a Step>,
) -> Option<(usize, Option<usize>)> {
    if written.is_empty() {
        return None;
    }
    let any_written = |from: usize, to: usize| touches(written, from, to);
    let mut read_stat: Option<Option<usize>> = None;
    for step in steps {
        match step {
            &Step::Copy(dst, src, len, _) => {
                // Done on the card in queue order ([`copy_late`]).
                if planned(step) {
                    continue;
                }
                if read_stat.is_none() && (any_written(src, src + len) || any_written(dst, dst + len)) {
                    read_stat = Some(Some(15));
                }
            }
            &Step::Fill(_, src, len, _) => {
                // Done on the card in the list's prelude ([`fill_late`]).
                if read_stat.is_none() && !planned(step) && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            &Step::HostRead(src, len, _) => {
                if read_stat.is_none() && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            Step::Refresh(shadow, address, len, _) => {
                if read_stat.is_none() && !planned(step) {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            // A refresh of exactly a range reads title memory as a refresh does.
            Step::Exact(shadow, address, len, _) => {
                if read_stat.is_none() {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            Step::Run(_) => return Some((WHY_RUN, None)),
            Step::GpuWrite(..) | Step::Host(_) => {}
        }
    }
    read_stat.map(|stat| (WHY_READ, stat))
}

/// [`late_blocked`] against `written` (joined) and `by_copy` (per owner);
/// `count` whether the kind of read is
/// counted for the frame line.
fn blocked_by(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    runs: &[&HostList],
    count: bool,
) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    let mut read_stat: Option<Option<usize>> = None;
    for list in runs {
        let deferred = list.deferred();
        if let Some((why, stat)) = blocked_by_steps(written, by_copy, &deferred.copies) {
            if why == WHY_RUN {
                return Some(WHY_RUN);
            }
            if read_stat.is_none() {
                read_stat = Some(stat);
            }
        }
    }
    if let Some(stat) = read_stat {
        if count
            && let Some(slot) = stat
        {
            LATE_STATS[slot].fetch_add(1, Ordering::Relaxed);
        }
        return Some(WHY_READ);
    }
    None
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
fn stale_under_flights(runs: &[&HostList]) -> bool {
    use std::sync::Arc;
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            // A range brought up to date exactly by the engine's size
            // (`Step::Exact`) leaves what shaders may be writing alone just
            // as a plain refresh does.
            let refreshed = match step {
                Step::Refresh(shadow, address, len, _) => Some((shadow, address, len)),
                Step::Exact(shadow, address, len, _) => Some((shadow, address, len)),
                _ => None,
            };
            if let Some((shadow, address, len)) = refreshed
                && shadow.writes_pending()
            {
                match spans.iter_mut().find(|s| Arc::ptr_eq(&s.0, shadow)) {
                    Some(s) => (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len)),
                    None => spans.push((shadow.clone(), *address, *address + *len)),
                }
            }
        }
    }
    // The title's bytes are put in beside the flights' writes; a settle is
    // still due where that could not be done. At most this many changed
    // runs go up to copies in the card's memory, each a copy of its own
    // there.
    let mut runs_left = 512;
    spans.iter().any(|(shadow, from, to)| shadow.merge_under_writes(*from, *to - *from, &mut runs_left))
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: usize, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(fence, value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind the
/// write's mark (the fence signal behind the list that holds the write,
/// [`Sent`]'s `writes`), which is the order the wait asks for; on the
/// flight's own host queue that is the queue's order, on the other a wait
/// for that value of the flight's queue's fence. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again. If it is met: per
/// host queue (`crate::queues`) the fence value it waits behind (0: none).
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if line.line.is_empty() && line.in_hand.is_empty() {
            return None;
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        // (With the relay: first the writes of flights being landed, which
        // the card has run.)
        // A write of a flight in the air counts from its own mark: the value
        // of the flight's host queue fence signalled behind the list that
        // holds it, which is the flight's own fence unless that list ends
        // at the write.
        let mut flight = None;
        let writes = line.in_hand.iter().map(|(at, what, n)| (None, at, what, n)).chain(line.line.iter().filter_map(|item| match item {
            Late::Run(f) => {
                flight = Some((f.queue, f.fence));
                None
            }
            Late::Write(at, what, n, mark) => Some((flight.map(|(q, f)| (q, f, *mark)), at, what, n)),
            Late::Signal(..) => None,
        }));
        for (by, at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        let mut after = [0; 2];
                        if let Some((queue, fence, mark)) = by {
                            after[queue] = if mark == 0 { fence } else { mark.min(fence) };
                            crate::queues::met_at(mark != 0 && mark < fence);
                        }
                        return Some(after);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return None;
        }
    }
    settle_now(WHY_VALUE);
    wait.met().then_some([0; 2])
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host() else {
        return;
    };
    let locking = crate::submitzones::within(crate::submitzones::Kind::Lock);
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    drop(locking);
    host.settle(&mut submitted, why);
}

/// [`settle_now`] for a fence the title blocks on.
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

/// Since the last frame-rate line, with [`late`]: the most host lists
/// waiting in [`Line::landed`] at once, and the longest time in
/// microseconds from a flight's landing to the reset of its lists.
static LAND_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The lander ([`late`]): resets the host lists of landed flights and keeps
/// them for reuse, as a queue does for the lists it ran
/// (`crate::list::recycle`: descriptor slots, scratch chunks, allocator
/// leases, each behind a lock of its own). A thread of its own, so that a
/// wait elsewhere (the helper's for the card or for a queue's release)
/// never leaves landed lists piling up with what they hold. It waits only
/// on the line's lock and [`LINE_LANDED`], and takes the whole list at
/// once; it is the only thread that takes from it, so nothing is given
/// back twice. No one waits for the list to drain: the count of lists in
/// the air ([`LATE_MOST`]) leaves landed lists out. It never ends; the
/// process ends it.
fn lander() {
    frame_thread();
    loop {
        let landed = {
            let mut line = line();
            while line.landed.is_empty() {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut line.landed)
        };
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Land);
        for (at, lists, order) in landed {
            crate::list::recycle(lists, &order);
            LAND_STATS[1].fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

/// The thread that looks at what queues hold once something was landed
/// away from a queue's own calls ([`late`]; it takes locks a waiter may
/// hold). It never ends; the process ends it.
fn late_helper() {
    frame_thread();
    loop {
        {
            let mut line = line();
            while !line.poke {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            line.poke = false;
        }
        let _zone = larp_tracy::zone!("queues looked at after a landing");
        crate::queue::release_held(false, crate::queue::Releaser::Helper);
    }
}

/// Starts the threads of [`late`], once: the one that looks at what
/// queues hold, the lander, and the one that lands flights.
fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("larp-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, "submissions: no thread to look at what queues hold once flights land");
        }
        // Without it landed lists would never come back for reuse.
        if let Err(e) = std::thread::Builder::new().name("larp-land".into()).spawn(lander) {
            fail(format_args!("no thread to reset the lists of landed submissions: {e}"));
        }
        tracing::debug!("submissions: sent to the card without a wait for each, landed by a thread of their own");
        // Without it nothing would ever land.
        if let Err(e) = std::thread::Builder::new().name("larp-relay".into()).spawn(relay_worker) {
            fail(format_args!("no thread to land submissions sent ahead: {e}"));
        }
    });
}

/// With [`late`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    if line.line.iter().any(|item| matches!(item, Late::Run(f) if f.queue == crate::queues::COMPUTE)) {
        crate::queues::settled();
    }
    let was_working = working(false);
    let zone = crate::submitzones::within(crate::submitzones::Kind::Landings);
    let waiting = std::time::Instant::now();
    let noted = crate::stall::doing(crate::stall::Doing::LineWait, why as u64);
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(noted);
    drop(line);
    drop(zone);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
    crate::stutter::add(crate::stutter::Work::Card, us);
    crate::cardmem::waited_on_card(us);
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`late`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
struct RelayFetch {
    list: Prelude,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The last value signalled on `fence`.
    sent: u64,
    /// Buffer, mapping, bytes.
    buffer: Option<(ID3D12Resource, usize, u64)>,
    /// When (coarse ms) `buffer` was last made or used; the relay thread lets
    /// it go when idle (`relay_worker`).
    used: u64,
}

/// The thread that lands flights ([`late`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. It takes neither the submission lock nor
/// anything a caller of [`Host::settle`] may hold: resetting the landed
/// lists is left to [`lander`], looking at what queues hold to
/// [`late_helper`].
fn relay_worker() {
    frame_thread();
    let Some(host) = host() else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    crate::copystat::own_thread();
    // Its merges spread over threads are counted apart from the submitting
    // thread's refreshes and snapshots.
    crate::shadow::wide_behind();
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                    if fetch.as_ref().is_some_and(|f| f.buffer.is_some()) {
                        // A fetch buffer is held: look again in a second
                        // whether it has been idle long enough to let go.
                        let (l, timeout) = RELAY_MOVED
                            .wait_timeout(line, std::time::Duration::from_secs(1))
                            .unwrap_or_else(|e| e.into_inner());
                        line = l;
                        if timeout.timed_out() && line.line.is_empty() {
                            break Ok(Vec::new());
                        }
                    } else {
                        line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    }
                    continue;
                }
                let fences: Vec<Option<(usize, u64)>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some((flight.queue, flight.fence)),
                        _ => None,
                    })
                    .collect();
                // SAFETY: plain queries.
                let completed = host.fences.each_ref().map(completed_or_removed);
                let n = landable(&fences, completed);
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or((crate::queues::GRAPHICS, 0)));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                break Ok(items);
            }
        };
        match next {
            // Nothing came in for a second while a fetch buffer is held. Its
            // last use was waited for on this thread (`relay_card_back`), so
            // it is let go here, outside the line's lock, once idle.
            Ok(items) if items.is_empty() => {
                if let Some(f) = fetch.as_mut()
                    && f.buffer.is_some()
                    && fetch_idle(f.used, coarse_ms(), ram_idle_ms(available_physical_ram()))
                {
                    f.buffer = None;
                }
            }
            Ok(items) => host.relay_land(items, &mut fetch),
            Err((queue, target)) => {
                let waiting = std::time::Instant::now();
                // SAFETY: the flight's queue's fence and this thread's event.
                let waited = unsafe {
                    host.fences[queue].SetEventOnCompletion(target, event).map(|()| {
                        wait_card(event, "the relay");
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// [`late`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards).
fn relay_hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("relay: hand back what shaders wrote");
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    if work.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    // Looked through without a lock: a piece that changes meanwhile (a
    // later flight writing, the title's bytes going in) is found now or by
    // that flight's landing, and the merge looks again under the lock.
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    let (mut now, mut title) = (Vec::new(), Vec::new());
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let mut written = 0;
        for (at, n) in found {
            written += shadow.relay_merge(at, n, &mut now, &mut title);
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
        let _ = (from, to);
    }
}

/// For the frame-rate line, with [`late`]: what the line of flights did
/// per frame since the last one.
fn late_line(frames: f64) {
    if !late() {
        return;
    }
    let s: Vec<f64> = LATE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::debug!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles, {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         another copy {:.1}), a step of ours {:.1}, lists in the air {:.1}, \
         a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        s[WHY_MOST],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    {
        let most = LAND_STATS[0].swap(0, Ordering::Relaxed);
        let longest = LAND_STATS[1].swap(0, Ordering::Relaxed) as f64 / 1000.0;
        let r = crate::queue::release_waited().map(|us| us as f64 / 1000.0 / frames);
        let coalesced = crate::queue::coalesced();
        tracing::debug!(
            "landed lists: at most {most} waiting at once for their reset, {longest:.2} ms the longest from a landing to its reset; \
             waiting to look at what queues hold, per frame: the title's queue calls {:.2} ms, its presents {:.2}, \
             fence signals {:.2}, the thread that looks after a landing {:.2}, the memory value watcher {:.2}; \
             held parts coalesced into the part before them {:.1} a frame ({:.1} lists)",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
            coalesced[0] as f64 / frames,
            coalesced[1] as f64 / frames,
        );
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        tracing::debug!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, a blocking fence wait {:.1}",
            w[WHY_SYNC],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_FENCE],
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let r: Vec<u64> = READ_SETTLES.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        let n = r[0].max(1) as f64;
        tracing::debug!(
            "settles for title memory read per frame (with the relay): {:.1}, each {:.1} ms; flights in the air when \
             one began {:.1}, still in the air when it ended {:.1} (the card kept busy behind it), {:.1} of them \
             left nothing in the air (the card idle until the next submission is prepared); {:.1} ms of the \
             relay's waits for fetches of card copies' pieces ended inside them (a fetch runs behind every flight \
             sent before it, so pieces come down inside their own flight where they can); \
             of the settling submissions' steps, {:.0} of {:.0} came before the first one the flights block (those \
             could be done while waiting); settles for the sweep (at least {} ms apart): {:.2} a frame, {:.1} \
             ms a frame",
            r[0] as f64 / frames,
            r[3] as f64 / 1e3 / n,
            r[1] as f64 / n,
            r[2] as f64 / n,
            r[5] as f64 / frames,
            r[4] as f64 / 1e3 / frames,
            r[8] as f64 / n,
            r[9] as f64 / n,
            SWEEP_SETTLE_MS,
            r[6] as f64 / frames,
            r[7] as f64 / 1e3 / frames,
        );
        let l: Vec<u64> = FILL_LATE.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  fills of upload memory that met flights' writes when their submission began, per frame \
             (on: {}): {:.1}; done on the card in their list's prelude {:.1} ({:.3} MB, in {:.1} \
             lists' preludes, each a barrier that waits for the work before it, the copies and a barrier for the \
             scratch); the others on the CPU after the flights they meet: before their list's steps {:.1} waits \
             ({:.1} ms), the rest found those flights landed by then",
            u8::from(fill_late()),
            l[3] as f64 / frames,
            l[0] as f64 / frames,
            l[4] as f64 / 1e6 / frames,
            l[5] as f64 / frames,
            l[1] as f64 / frames,
            l[2] as f64 / 1e3 / frames,
        );
        tracing::debug!(
            "  tables' constant views in the fed graphics heap, read in the heap view with no copy: {:.1} a frame",
            CONSTANTS_IN_PLACE.swap(0, Ordering::Relaxed) as f64 / frames,
        );
        let c: Vec<f64> = CARD_CONSTANTS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  constant views of bytes in a buffer on the card, a frame: tables' views of what flights write {:.1} \
             bound where they are, {:.1} copied on the card for not lying on 256 bytes, {:.1} for the view's room; \
             of memory the GPU owns {:.1} bound where they are, {:.1} copied for not lying on 256 bytes, {:.1} for \
             the view's room; root views of memory the GPU owns not on 256 bytes, copied {:.1}; of the tables' \
             views not on 256 bytes of their host buffer, {:.1} at a title address on 256 bytes, {:.1} inside a \
             piece: {:.1} filled on the CPU from its system copy (no copy), and copied on the card {:.1} of a \
             piece a program was declared to write, {:.1} with no scratch memory (a copy on the card is three \
             legacy barrier calls and ends an open render pass)",
            c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11],
        );
        let w: Vec<f64> = WIDE_REFRESH.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        let lw: Vec<f64> = crate::watch::LOCK_WAITS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        tracing::debug!(
            "the refreshes spread over threads per frame: {:.1} flushes, {:.1} ms of wall time, \
             {:.0} jobs (a copy each) of {:.1} ms in all (so {:.1} threads at once on average), the longest job of each \
             flush {:.1} ms summed, the submitting thread in jobs itself {:.1} ms (it stood {:.1} ms waiting for the \
             others); waits for the guards' lock {:.1} ms ({:.0} of 0.1 ms or more), for the write-watch journal's {:.1} \
             ms ({:.0}), all threads",
            w[0] / frames,
            w[1] / 1e3 / frames,
            w[2] / frames,
            w[3] / 1e3 / frames,
            w[3] / w[1].max(1.0),
            w[4] / 1e3 / frames,
            w[5] / 1e3 / frames,
            (w[1] - w[5]).max(0.0) / 1e3 / frames,
            lw[0] / 1e3 / frames,
            lw[2] / frames,
            lw[1] / 1e3 / frames,
            lw[3] / frames,
        );
        let p = crate::shadow::wide_stats().map(|v| v as f64);
        let notes = crate::stall::notes();
        tracing::debug!(
            "  the threads kept for work spread over threads, per frame: calls from the submitting side {:.1}, {:.1} ms \
             of wall time, {:.1} ms of it waiting for the kept threads after its own jobs; calls from the thread that \
             lands flights {:.1}, {:.1} ms, {:.1} ms waiting; jobs of another call run by a caller {:.1}; the stall \
             diagnostic's notes {:.0} and lock takers noted {:.0}",
            p[0] / frames,
            p[1] / 1e3 / frames,
            p[2] / 1e3 / frames,
            p[3] / frames,
            p[4] / 1e3 / frames,
            p[5] / 1e3 / frames,
            p[6] / frames,
            notes[0] as f64 / frames,
            notes[1] as f64 / frames,
        );
        let g = crate::shadow::gaps_stats().map(|v| v as f64);
        tracing::debug!(
            "  refreshes around ranges shaders of flights in the air may be writing, per frame: {:.0}, in {:.0} gaps",
            g[0] / frames,
            g[1] / frames,
        );
        let d = crate::shadow::snap_stats().map(|v| v as f64);
        tracing::debug!(
            "  shader-written ranges declared per frame: {:.0} declarations (their time: the phase \
             \"submission: shader-written ranges declared\"; {:.1} ms waiting for the copy's declared ranges' lock, {:.1} for the flights' counts', {:.1} for the snapshot's), each finding {:.1} \
             declared ranges and {:.1} flights' counted ranges in its copy on average; {:.0} found the snapshot's memory \
             without its lock, {:.1} snapshot buffers made ({:.1} ms); {:.1} MB noted for snapshots, taken in {:.1} \
             takings of {:.1} ms",
            d[0] / frames,
            d[2] / 1e3 / frames,
            d[3] / 1e3 / frames,
            d[4] / 1e3 / frames,
            d[1] / d[0].max(1.0),
            d[11] / d[0].max(1.0),
            d[12] / frames,
            d[6] / frames,
            d[7] / 1e3 / frames,
            d[10] / 1e6 / frames,
            d[8] / frames,
            d[9] / 1e3 / frames,
        );
        let k: Vec<[f64; 2]> = crate::safecopy::NOT_IN_PLACE
            .iter()
            .map(|r| [r[0].swap(0, Ordering::Relaxed) as f64 / frames, r[1].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames])
            .collect();
        tracing::debug!(
            "reads of title memory through the kernel per frame, by why not in place: into title memory {:.0} \
             ({:.1} MB), the runtime changing the mapping {:.0} ({:.1} MB), the guards' lock held {:.0} ({:.1} MB), view \
             memory not read-only by us now (open for writing, absent, an alias) {:.0} ({:.1} MB), memory the guards \
             do not keep (write-watched heaps, windows) {:.0} ({:.1} MB)",
            k[0][0], k[0][1], k[2][0], k[2][1], k[3][0], k[3][1], k[4][0], k[4][1], k[5][0], k[5][1],
        );
        let c: Vec<u64> = CARD_ORDER.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  done on the card in queue order instead of settling, per frame: title buffer copies whose bytes \
             flights write (on: {}) {:.1} ({:.3} MB; with {:.1} card copies of their bytes into other \
             copies over the destination that the submission refreshes after the copy), {:.1} left to the settle; \
             refreshes over bytes another copy's shaders write (on: {}) {:.1} followed by card \
             copies ({:.3} MB; {:.1} of them of copies not in the card's memory: windows), {:.1} left to the settle \
             (the first ones of each kind are said once, with why); {:.1} steps taken off the plan after the asking \
             (the title wrote their source under the flights' writes: copies, refreshes and fills), \
             and the waits that made {:.1} ms",
            u8::from(copy_late()),
            c[0] as f64 / frames,
            c[1] as f64 / 1e6 / frames,
            c[8] as f64 / frames,
            c[2] as f64 / frames,
            u8::from(refresh_late()),
            c[3] as f64 / frames,
            c[4] as f64 / 1e6 / frames,
            c[9] as f64 / frames,
            c[5] as f64 / frames,
            c[6] as f64 / frames,
            c[7] as f64 / 1e3 / frames,
        );
        let r: Vec<f64> = RECHECK.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  steps taken off the plan after the asking, per frame, by why their source counted as written under \
             the flights' writes (not write-watched / the asking did not cover it / a 64 KiB page of it written \
             since the copy took it): title buffer copies {:.1} / {:.1} / {:.1}, refreshes (by piece) {:.1} / {:.1} / \
             {:.1}, fills {:.1} / {:.1} / {:.1}",
            r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8],
        );
        let f: Vec<u64> = READ_FIRST.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  the first blocked step of those settles, per frame: a fill of upload memory only one host copy's \
             shaders may write {:.1} (a copy on the card behind the flights could take it without the settle), \
             another fill {:.1}, a title buffer copy {:.1}, a read of ours {:.1}, a refresh of a copy over bytes \
             another copy's shaders write {:.1}, a step that may write title memory {:.1}; it read {:.3} MB on \
             average, and met {:.1} MB of declared shader writes",
            f[0] as f64 / frames,
            f[1] as f64 / frames,
            f[2] as f64 / frames,
            f[3] as f64 / frames,
            f[4] as f64 / frames,
            f[5] as f64 / frames,
            f[6] as f64 / 1e6 / n,
            f[7] as f64 / 1e6 / n,
        );
    }
    {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "the relay per frame: {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        if inflight_fetch() {
            let i: Vec<f64> = INFLIGHT_STATS.iter().map(|i| i.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::debug!(
                "card copies' pieces fetched inside their flights per frame: {:.1} pieces \
                 ({:.2} MB) merged with no fetch of their own; {:.1} landings fetched after their flight (the wait above), {:.1} of \
                 them because a flight's pieces overflowed the slots",
                i[0],
                i[1] / (1 << 20) as f64,
                i[3],
                i[2],
            );
        }
    }
    {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::debug!(
            "title bytes put in under flights' shader writes per frame: {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    // Indexed by copy, in first-seen order as the scan this replaces
    // left them (see `closed_ranges` for why the cost matters here).
    let mut back: Vec<Declared> = Vec::new();
    let mut at: FastMap<usize, usize> = FastMap::default();
    let mut add = |shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize| {
        let range = (address, address + len);
        match at.get(&(std::sync::Arc::as_ptr(shadow) as usize)) {
            Some(&i) => {
                if !back[i].1.contains(&range) {
                    back[i].1.push(range);
                }
            }
            None => {
                at.insert(std::sync::Arc::as_ptr(shadow) as usize, back.len());
                back.push((shadow.clone(), vec![range]));
            }
        }
    };
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                add(shadow, *address, *len);
            }
        }
        // What the list's card copies write ([`copy_late`]).
        for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            add(shadow, *address, *len);
        }
    }
    back
}

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// ([`late`]) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
fn read_backs(list: &HostList) {
    // Diagnostics: the constants the list read in the heap view, against
    // what they held at its submission.
    #[cfg(feature = "diagnostics")]
    list.deferred().heap_constants.compare();
    let texture_backs = std::mem::take(&mut list.deferred().texture_backs);
    if !texture_backs.is_empty() {
        crate::copyback::ran(texture_backs);
    }
    let readback_backs = std::mem::take(&mut list.deferred().readback_backs);
    if !readback_backs.is_empty() {
        crate::copyback::readbacks::land(readback_backs);
    }
    for (buffer, at, [row, rows, pitch]) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours, written by the list that has
        // run; the title's destination holds every row (checked when the
        // copy was recorded).
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for line in 0..*rows {
                    std::ptr::copy_nonoverlapping(from.add(line * row.next_multiple_of(256)), (*at as *mut u8).add(line * pitch), *row);
                }
                buffer.Unmap(0, None);
            }
        }
    }
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
fn hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("hand back what shaders wrote");
    // Every range first (the pieces that differ, found on several threads),
    // then the merges, in order. Each byte compared once: the world
    // declares dozens of views of its 174 MB heap that overlap almost
    // entirely, and comparing every one whole was gigabytes a frame
    // (0.3-0.5 s) for the few MB shaders wrote. Only ranges that overlap or
    // touch are joined: what lies between two was not given to shaders
    // (the snapshot does not hold it).
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            continue;
        }
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let written = shadow.copy_back_with(*from, to - from, found);
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
    }
    for (shadow, declared) in back {
        shadow.copy_back_done(declared);
    }
}

impl Host {
    /// Whether the host runs mesh shaders at shader model 6.6 (translated
    /// mesh shaders need both); logged once.
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mesh = self.caps.mesh_shaders();
            tracing::info!(supported = mesh, "host device: mesh shaders");
            mesh
        })
    }

    /// The host device as `ID3D12Device10` if it reports relaxed format
    /// casting (`D3D12_OPTIONS12.RelaxedFormatCastingSupported`): what makes
    /// a texture castable to formats outside its family
    /// (`crate::formatviews`); with the answer and whether the device has
    /// that interface. Asked once.
    pub(crate) fn format_casting(&self) -> (Option<&'static ID3D12Device10>, bool, bool) {
        static CASTING: OnceLock<(Option<ID3D12Device10>, bool, bool)> = OnceLock::new();
        let (device, relaxed, device10) = CASTING.get_or_init(|| {
            let relaxed = self.caps.relaxed_format_casting;
            let device = self.device.cast::<ID3D12Device10>().ok();
            let device10 = device.is_some();
            (device.filter(|_| relaxed), relaxed, device10)
        });
        (device.as_ref(), *relaxed, *device10)
    }

    /// The host device as `ID3D12Device10`, whose creation calls take a
    /// texture's first layout (`crate::resource` `host_texture`).
    pub(crate) fn device10(&self) -> Option<&'static ID3D12Device10> {
        static DEVICE: OnceLock<Option<ID3D12Device10>> = OnceLock::new();
        DEVICE.get_or_init(|| self.device.cast().ok()).as_ref()
    }

    /// Whether the host GPU supports the depth bounds test; logged once.
    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let supported = self.caps.depth_bounds;
            tracing::info!(supported, "host device: depth bounds test");
            supported
        })
    }

    /// A new list, open for recording on one of this thread's allocators.
    #[track_caller]
    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.counted_list(true)
    }

    /// A new list, closed and on no allocator, as one given back is
    /// ([`HostList::release`]): [`HostList::reset`] opens it.
    #[track_caller]
    pub(crate) fn new_closed_list(&self) -> windows::core::Result<HostList> {
        self.counted_list(false)
    }

    #[track_caller]
    fn counted_list(&self, open: bool) -> windows::core::Result<HostList> {
        crate::made::at("host list", 0);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(open);
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// An allocator and a closed list of their own, for the card copies'
    /// lists ([`CardWork`], [`RelayFetch`]): sent and waited for on threads
    /// of their own, they keep their allocators.
    #[track_caller]
    fn own_pair(&self) -> Option<Prelude> {
        crate::made::at("allocator and list", 0);
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator =
                    self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    self.device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                close_list(&list)?;
                Ok((allocator, list))
            })()
        };
        match made {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: no allocator and list");
                None
            }
        }
    }

    /// A closed list of `kind` (`crate::allocators`) on no allocator, for a
    /// list of ours opened on the allocators of the thread that records it
    /// (preludes, lists behind, the sends ahead of a submission).
    #[track_caller]
    fn closed_list(&self, kind: usize) -> Option<ID3D12GraphicsCommandList> {
        crate::made::at(if kind == crate::allocators::COPY { "copy list" } else { "list" }, 0);
        match crate::allocators::closed_list(kind, &self.device) {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "host lists: no list of our own");
                None
            }
        }
    }

    /// [`Host::closed_list`] for a host list's prelude or list behind,
    /// counted as a prelude ([`LISTS`]).
    #[track_caller]
    fn prelude_list(&self) -> Option<ID3D12GraphicsCommandList> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        self.closed_list(crate::allocators::DIRECT)
    }

    /// A host list, open on one of this thread's allocators or closed on
    /// none.
    fn make_list(&self, open: bool) -> windows::core::Result<HostList> {
        let _zone = larp_tracy::zone!("host list made");
        let (lease, list) = if open {
            let (lease, list) = crate::allocators::create(crate::allocators::DIRECT, &self.device)?;
            (Some(lease), list)
        } else {
            (None, crate::allocators::closed_list(crate::allocators::DIRECT, &self.device)?)
        };
        {
            let prelude = OnceLock::new();
            #[cfg(feature = "diagnostics")]
            crate::passes::watch(&list);
            let list7 = list.cast::<ID3D12GraphicsCommandList7>()?;
            Ok(HostList {
                raw: list,
                raw7: list7,
                unused: std::sync::atomic::AtomicBool::new(true),
                unopened: std::sync::atomic::AtomicBool::new(false),
                deferred: Mutex::default(),
                held_lately: Default::default(),
                kept_seen: Default::default(),
                pipelines_seen: Default::default(),
                scratch: Mutex::default(),
                table_holds: Default::default(),
                named: Mutex::default(),
                entries: Mutex::default(),
                away: Mutex::default(),
                has_away: std::sync::atomic::AtomicBool::new(false),
                has_barrier: std::sync::atomic::AtomicBool::new(false),
                title: false,
                dirty: std::sync::atomic::AtomicBool::new(lease.is_some()),
                twins: Mutex::default(),
                twin_kept: Mutex::default(),
                has_twin_kept: std::sync::atomic::AtomicBool::new(false),
                late: Mutex::default(),
                has_late: std::sync::atomic::AtomicBool::new(false),
                pass_state: std::sync::atomic::AtomicBool::new(false),
                heaps_state: std::sync::atomic::AtomicBool::new(false),
                uses_changed: std::sync::atomic::AtomicU64::new(0),
                texture_writes: std::sync::atomic::AtomicU64::new(0),
                prelude,
                behind: OnceLock::new(),
                late_side: OnceLock::new(),
                leases: Mutex::new([lease, None, None, None]),
                pipelines: Mutex::default(),
                budget: crate::oom::OnceRetry::new(),
                card_budget: crate::oom::OnceRetry::new(),
                indirect_args: Mutex::default(),
                card_constants: Mutex::default(),
                card_reads: Mutex::default(),
                repeat: std::sync::atomic::AtomicU8::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                card_fills: Mutex::default(),
                card_declared: Mutex::default(),
                card_closed: Mutex::default(),
                id: std::sync::atomic::AtomicU64::new(fresh_id()),
                delivery: Default::default(),
                refresh_epoch: std::sync::atomic::AtomicU64::new(0),
                counts: Default::default(),
                diag: Default::default(),
                _alive: Counted::new(),
                queries: crate::query::OnList::default(),
                zones: crate::cardzones::OnList::default(),
                notes: Mutex::default(),
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                barrier_marks: Mutex::default(),
            })
        }
    }

    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: plain fences on our device.
                let fence = || unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok();
                let now = std::time::Instant::now();
                Some(CardClock {
                    fences: [fence()?, fence()?],
                    host: self.fences.clone(),
                    state: Mutex::new(ClockState {
                        sent: [0; 2],
                        idle: [Some(now); 2],
                        none: None,
                        waits: Default::default(),
                        held: [None; 2],
                        both: None,
                    }),
                    sent: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                    waits: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
                let name = format!("larp-card-clock-{}", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_watch(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its idle times stay 0");
                }
                let name = format!("larp-card-clock-{}-held", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_held(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its held times stay 0");
                }
            }
        });
        Some(clock)
    }

    /// A list for the sends ahead of a submission ([`Host::small_send`]
    /// and the others), open on one of this thread's allocators: one whose
    /// submission has finished, or a new one. [`keep_small`] keeps it once
    /// it is closed and sent.
    fn small_list(&self) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            // Those whose submission has finished give their allocators back.
            for (_, lease, ..) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(crate::allocators::DIRECT)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(crate::allocators::DIRECT, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "submissions: a list sent ahead of one did not open");
                None
            }
        }
    }

    /// The one list the layer's sends ahead of the submission this thread
    /// prepares record into (uploads into texture objects, the texture
    /// events' uploads, readback objects' bytes up), opened at the first of
    /// them; [`Host::ahead_send`] sends it, once, before the submission's
    /// lists. One `ExecuteCommandLists` and one clock signal a submission
    /// for all of them, where each had its own: the commands stay in the
    /// order they were made, and each send's wait on the queue
    /// ([`Host::graphics_send`]) is put on it before the list goes.
    fn ahead_list(&self) -> Option<ID3D12GraphicsCommandList> {
        AHEAD.with(|ahead| {
            let mut ahead = ahead.borrow_mut();
            if ahead.is_none() {
                let small = self.small_list()?;
                crate::cardzones::layer(&small.1, true, "layer: sends ahead of a submission");
                *ahead = Some((small, Vec::new()));
            }
            ahead.as_ref().map(|((_, list), _)| list.clone())
        })
    }

    /// Copies the list of [`Host::ahead_list`] names, kept with it until
    /// its submission has finished.
    fn ahead_hold(held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
        AHEAD.with(|ahead| {
            if let Some((_, kept)) = ahead.borrow_mut().as_mut() {
                kept.extend(held);
            }
        });
    }

    /// The list of [`Host::ahead_list`], if one was opened for submission
    /// `number`: closed and sent to the graphics queue, kept until the
    /// submission has finished.
    fn ahead_send(&self, number: u64) {
        let Some(((lease, list), held)) = AHEAD.with(|ahead| ahead.borrow_mut().take()) else {
            mips_sent_ahead();
            return;
        };
        crate::cardzones::layer_close(&list);
        // SAFETY: a list of ours, open, recorded on this thread; our queue.
        let sent = unsafe {
            crate::submitzones::host(|| -> windows::core::Result<()> {
                close_list(&list)?;
                crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                Ok(())
            })
        };
        crate::submitwork::executed(crate::queues::GRAPHICS, 1);
        crate::submitwork::add(crate::submitwork::AHEAD_LISTS, 1);
        if let Err(e) = sent {
            fail(format_args!("the sends ahead of a submission could not be sent ({e})"));
        }
        mips_sent_ahead();
        self.card_sent(crate::queues::GRAPHICS);
        keep_small(number, (lease, list), held);
    }

    /// A list of ours with the title's wait for earlier work as
    /// `crate::barriers::sync_wait` records it, for a title list submitted
    /// again with no reset since ([`Repeat`]): one of the small lists, kept
    /// until submission `number` has finished, so that no list is sent
    /// again while it may be on the card. `None` where no list could be
    /// had, the wait not be recorded or the list not be closed.
    fn sync_list(&self, number: u64) -> Option<ID3D12CommandList> {
        let (lease, list) = self.small_list()?;
        crate::cardzones::layer(&list, false, "layer: title's waits for earlier work, recorded again");
        let recorded = crate::barriers::sync_on(&list).is_ok();
        // (A list not sent is not closed for the card's times: they are
        // not read.)
        if recorded {
            crate::cardzones::layer_close(&list);
        }
        // Closed also where nothing was recorded, as a list kept is;
        // a refusal for want of memory is asked again (`close_list`).
        let closed = close_list(&list).is_ok();
        let out = if recorded && closed { list.cast().ok() } else { None };
        keep_small(number, (lease, list), Vec::new());
        out
    }

    /// Ahead of submission `number`'s lists, and of the card's other copies
    /// ([`Host::card_before`]): the bytes of taken buffers of the
    /// write-combined heap and of buffer objects waiting to go up to their
    /// copies (`crate::shadow::owned_sends`, `crate::wcheap`,
    /// `crate::bufobj`).
    ///
    /// Buffer objects' and taken buffers' go to the copy queue
    /// ([`Host::copy_send`]), in the order they were taken, and order
    /// neither host queue: every host submission from this one on goes
    /// behind them ([`Host::behind_copies`]). Each was taken at the title's
    /// event for its bytes (a write lock's close, initial data, a use under
    /// an open lock), into a buffer of its own in the card's memory. On the
    /// console a CPU write there is seen by all GPU work that has not run, so
    /// the title itself keeps lists still to run from depending on those
    /// bytes as they were: a buffer object no shader writes (it leaves the
    /// class otherwise), and a taken ring member is written by the CPU again
    /// only once the lists of its last use are behind the title's latency
    /// limit, their async work joined to the graphics queue.
    /// Nothing the layer's own work in a list does reads or writes
    /// these copies (their shader writes are not declared, compared or
    /// copied back).
    ///
    /// A readback object's (`crate::copyback`) stays on the graphics queue
    /// behind every compute flight the card may still run: the layer copies
    /// it back behind its writers, and no rule of the title's read so far
    /// orders a CPU write into it against that.
    /// Unified path (`LARP_OPT_COPY_BATCH`): drains disjoint `pieces_send`,
    /// `small_send` (non-readback), and `heapfeed` copies into a single
    /// `copy_send_refs` submission with zero per-copy COM clones and batched retirement.
    fn small_and_heap_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("small_and_heap_send");
        let pieces = crate::pieces::take();
        let owned_all = if crate::shadow::owned_sends_waiting() {
            crate::shadow::owned_sends(number)
        } else {
            Vec::new()
        };
        let (owned, up): (Vec<_>, Vec<_>) = owned_all
            .into_iter()
            .partition(|send| send.copy.readback().is_some());
        let heap = if crate::heapfeed::queued() {
            crate::heapfeed::take_for_send(number)
        } else {
            None
        };
        let total = pieces.len() + up.len() + heap.as_ref().map_or(0, |(q, _)| q.len());
        // `LARP_FEED_SCATTER`: the fed heap's copies as one pass on the card
        // in the sends ahead; where that cannot be had, as before.
        let scattered = match &heap {
            Some((queued, buffer)) if crate::feedscatter::on() && !queued.is_empty() => {
                let done = self.heap_scatter(number, queued, buffer);
                if !done {
                    self.heap_scatter_fallback();
                }
                done
            }
            _ => false,
        };
        if total > 0 {
            if !pieces.is_empty() {
                crate::sparse::send(self);
                self.copies_behind_tiles();
            }
            let mut copies: Vec<CopyRef<'_>> = Vec::with_capacity(total);
            for c in &pieces {
                copies.push(CopyRef {
                    class: c.class,
                    to: &c.to,
                    from: &c.from,
                    offset: c.offset,
                    at: c.at,
                    len: c.len,
                });
            }
            for send in &up {
                copies.push(CopyRef {
                    class: if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken },
                    to: &send.copy.buffer,
                    from: &send.upload,
                    offset: send.offset,
                    at: 0,
                    len: send.len,
                });
            }
            if let Some((ref queued, ref buffer)) = heap
                && !scattered
            {
                for q in queued {
                    copies.push(CopyRef {
                        class: CopyClass::Heap,
                        to: buffer,
                        from: &q.buffer,
                        offset: q.offset,
                        at: q.at,
                        len: q.len,
                    });
                }
            }
            self.copy_send_refs(number, &copies);
            drop(copies);
            if !pieces.is_empty() {
                crate::pieces::sent(&pieces);
            }
            // The cohort as budgeted entries, not one tuple counted as
            // one object: pieces in chunks of 128 copies (two COM
            // references each), own upload buffers one entry each at
            // their copy length (a lower bound on the buffer, which is
            // at least that large), shadows in chunks of 256 at their
            // window bytes. Order is the old tuple's drop order.
            let mut cohort: Vec<(usize, usize, Box<dyn std::any::Any + Send>)> = Vec::new();
            let mut pieces = pieces.into_iter();
            loop {
                let chunk: Vec<CopyUp> = pieces.by_ref().take(REAP_CHUNK_COUNT / 2).collect();
                if chunk.is_empty() {
                    break;
                }
                let bytes = chunk
                    .iter()
                    .fold(0usize, |acc, c| acc.saturating_add(c.len as usize));
                let count = 2 * chunk.len();
                cohort.push((bytes, count, Box::new(chunk)));
            }
            let mut retired_shadows: Vec<std::sync::Arc<crate::shadow::Shadow>> =
                Vec::with_capacity(up.len());
            for send in up {
                if send.own_buffer() {
                    cohort.push((send.len as usize, 1, Box::new(send.upload)));
                }
                retired_shadows.push(send.copy);
            }
            if let Some((queued, _buffer)) = heap {
                for q in queued {
                    if q.arena.is_none() {
                        cohort.push((q.len as usize, 1, Box::new(q.buffer)));
                    }
                }
            }
            let mut shadows = retired_shadows.into_iter();
            loop {
                let chunk: Vec<std::sync::Arc<crate::shadow::Shadow>> =
                    shadows.by_ref().take(REAP_CHUNK_COUNT).collect();
                if chunk.is_empty() {
                    break;
                }
                let bytes = chunk
                    .iter()
                    .fold(0usize, |acc, sh| acc.saturating_add(sh.len as usize));
                let count = chunk.len();
                cohort.push((bytes, count, Box::new(chunk)));
            }
            retire_release_batch(cohort);
        }
        if owned.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_READBACK, |t| {
            owned
                .iter()
                .any(|send| t.names(std::sync::Arc::as_ptr(&send.copy) as usize))
        });
        let Some(list) = self.ahead_list() else {
            fail(format_args!("no host list to send readback objects' bytes up"));
        };
        // SAFETY: the list's last submission finished; live buffers (held
        // with the list until this one has). Sent with the other sends
        // ahead ([`Host::ahead_send`]).
        unsafe {
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
            for send in &owned {
                list.CopyBufferRegion(&send.copy.buffer, 0, &send.upload, send.offset, send.len);
            }
        }
        let mut held: Vec<std::sync::Arc<crate::shadow::Shadow>> = Vec::with_capacity(owned.len());
        let mut cohort: Vec<(usize, usize, Box<dyn std::any::Any + Send>)> = Vec::new();
        for send in owned {
            if send.own_buffer() {
                cohort.push((send.len as usize, 1, Box::new(send.upload)));
            }
            held.push(send.copy);
        }
        retire_release_batch(cohort);
        Self::ahead_hold(held);
    }

    /// `LARP_FEED_SCATTER`: the fed heap's `queued` copies into the card
    /// buffer `buffer` as one pass on the card (`crate::feedscatter`), in
    /// the list of the sends ahead of submission `number`. Ahead of it the
    /// graphics queue goes behind the copy queue where the last send of the
    /// fed heap went there ([`FEED_SENT`]), so that a later byte never lands
    /// before an earlier one. False, with nothing sent, where the plan, the
    /// list, the pipeline or the table's memory cannot be had.
    fn heap_scatter(&self, number: u64, queued: &[crate::heapfeed::Queued], buffer: &ID3D12Resource) -> bool {
        let mut sources: Vec<&ID3D12Resource> = Vec::new();
        let copies: Vec<crate::feedscatter::Copy> = queued
            .iter()
            .map(|q| {
                let source = match sources.iter().position(|s| s.as_raw() == q.buffer.as_raw()) {
                    Some(i) => i,
                    None => {
                        sources.push(&q.buffer);
                        sources.len() - 1
                    }
                };
                crate::feedscatter::Copy { source, offset: q.offset, at: q.at, len: q.len }
            })
            .collect();
        let Some(plan) = crate::feedscatter::plan(&copies) else { return false };
        if FEED_SENT.load(Ordering::Relaxed) == FEED_BY_COPY_QUEUE {
            self.behind_copies(crate::queues::GRAPHICS);
        }
        let Some(list) = self.ahead_list() else { return false };
        if !crate::feedscatter::record(&list, number, buffer, &sources, &plan) {
            return false;
        }
        // A compute submission goes behind it as behind the other sends.
        self.sends_made.store(true, Ordering::Relaxed);
        FEED_SENT.store(FEED_BY_SCATTER, Ordering::Relaxed);
        true
    }

    /// The scatter could not be had for a send ([`Host::heap_scatter`]):
    /// its copies go as before, and where an earlier send was a scatter the
    /// copy queue first goes behind the graphics queue's work signalled so
    /// far (the earlier scatter's list among it), so that those copies'
    /// bytes land after the scatter's.
    fn heap_scatter_fallback(&self) {
        crate::submitwork::add(crate::submitwork::SCATTER_FALLBACKS, 1);
        if FEED_SENT.swap(FEED_BY_COPY_QUEUE, Ordering::Relaxed) == FEED_BY_SCATTER {
            let value = self.signalled[crate::queues::GRAPHICS].load(Ordering::Acquire);
            // SAFETY: a plain query; our copy queue and the graphics
            // queue's fence, at a value signalled on it already.
            unsafe {
                if completed_or_removed(&self.fences[crate::queues::GRAPHICS]) < value
                    && let Err(e) = self.copy_queue.Wait(&self.fences[crate::queues::GRAPHICS], value)
                {
                    fail(format_args!("the copy queue could not be told to wait for the fed heap's scatter ({e})"));
                }
            }
            crate::submitwork::add(crate::submitwork::WAITS, 1);
        }
    }

    fn small_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("small_send");
        let owned = if crate::shadow::owned_sends_waiting() { crate::shadow::owned_sends(number) } else { Vec::new() };
        if owned.is_empty() {
            return;
        }
        let (owned, up): (Vec<_>, Vec<_>) = owned.into_iter().partition(|send| send.copy.readback().is_some());
        if !up.is_empty() {
            let copies: Vec<CopyUp> = up
                .iter()
                .map(|send| CopyUp {
                    class: if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken },
                    to: send.copy.buffer.clone(),
                    from: send.upload.clone(),
                    offset: send.offset,
                    at: 0,
                    len: send.len,
                })
                .collect();
            self.copy_send(number, &copies);
            // Until this submission has finished (it is counted started),
            // whose queue runs behind the copies: the copies they go into,
            // and the upload buffers of their own (an arena's piece is kept
            // by its arena until then).
            for send in up {
                if send.own_buffer() {
                    retire(send.upload);
                }
                retire(send.copy);
            }
        }
        if owned.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_READBACK, |t| owned.iter().any(|send| t.names(std::sync::Arc::as_ptr(&send.copy) as usize)));
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list to send readback objects' bytes up"));
        };
        crate::cardzones::layer(&list, true, "layer: readback objects' bytes up");
        // SAFETY: the list's last submission finished; live buffers (held
        // with the list until this one has).
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                // What shaders of submissions before wrote, first.
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                // In the order they were made: a later one holds later bytes.
                for send in &owned {
                    list.CopyBufferRegion(&send.copy.buffer, 0, &send.upload, send.offset, send.len);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    close_list(&list)?;
                    crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        crate::submitwork::executed(crate::queues::GRAPHICS, 1);
        crate::submitwork::add(crate::submitwork::AHEAD_LISTS, 1);
        if let Err(e) = sent {
            fail(format_args!("readback objects' bytes could not be sent up ({e})"));
        }
        self.card_sent(crate::queues::GRAPHICS);
        let mut held: Vec<std::sync::Arc<crate::shadow::Shadow>> = Vec::new();
        for send in owned {
            // Until this submission has finished (it is counted started);
            // an arena's piece is kept by its arena until then.
            if send.own_buffer() {
                retire(send.upload);
            }
            held.push(send.copy);
        }
        keep_small(number, (lease, list), held);
    }

    /// A list of the copy queue's for [`Host::copy_send`], open on one of
    /// this thread's copy allocators: one whose submission has finished, or
    /// a new one. [`keep_copy`] keeps it once it is closed and sent.
    fn copy_list(&self) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let mut dropped_leases = Vec::new();
        let kept = {
            let mut pool = COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            // Those whose submission has finished give their allocators back
            // (dropped outside COPY_LISTS so allocator.Reset() does not hold the lock).
            for (_, lease, _) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                if let Some(l) = lease.take() {
                    dropped_leases.push(l);
                }
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        drop(dropped_leases);
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(crate::allocators::COPY)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(crate::allocators::COPY, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "copy queue: no list");
                None
            }
        }
    }

    /// Ahead of submission `number`'s lists, under the submission lock:
    /// `copies` go to the copy queue in the order given, which is the order
    /// their bytes were taken ([`copy_runs`]: a copy all of whose bytes
    /// later ones write is left out; each run is a list of its own and an
    /// `ExecuteCommandLists` call of its own, in order, its copies writing no
    /// byte another copy of the run writes; a byte two runs write is written
    /// by the later run last, the calls finishing in order on the queue).
    /// The copy queue's fence is signalled behind them where the next host
    /// submission's queue goes behind them ([`Host::behind_copies`]), so
    /// that one submission's sends of every class take one signal. The lists
    /// are used again once submission `number` has finished; what they read
    /// and write (the upload buffers and the destinations) is the caller's
    /// to keep until then.
    pub(crate) fn copy_send(&self, number: u64, copies: &[CopyUp]) {
        if copies.is_empty() {
            return;
        }
        let refs: Vec<CopyRef<'_>> = copies
            .iter()
            .map(|c| CopyRef {
                class: c.class,
                to: &c.to,
                from: &c.from,
                offset: c.offset,
                at: c.at,
                len: c.len,
            })
            .collect();
        self.copy_send_refs(number, &refs);
    }

    pub(crate) fn copy_send_refs(&self, number: u64, copies: &[CopyRef<'_>]) {
        let _zone = larp_tracy::zone!("copy_send");
        if copies.is_empty() {
            return;
        }
        let opt = crate::perf_flags::opt_copy_batch();
        let runs = copy_runs(copies, opt);
        if runs.is_empty() {
            return;
        }
        // SAFETY (each use): an open list of ours; live buffers the caller
        // keeps until submission `number` has finished.
        let emit_run = |list: &ID3D12GraphicsCommandList, run: &[usize], local: &mut [u64; 2 * COPY_CLASSES]| unsafe {
            emit_copy_run(list, copies, run, local, opt)
        };
        let mut first_list: Option<Small> = None;
        if opt && runs.len() > 1 && self.copy_list_barrier() {
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            if let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() {
                let global = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COPY,
                    SyncAfter: D3D12_BARRIER_SYNC_COPY,
                    AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                    AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
                };
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
                };
                let mut local = [0u64; 2 * COPY_CLASSES];
                // SAFETY: `list` is open on this thread's copy allocator; buffers
                // stay live until `number` finishes; global COPY_DEST->COPY_DEST
                // enhanced barrier orders overlapping runs on a COPY queue.
                let sent = unsafe {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        for (r_idx, run) in runs.iter().enumerate() {
                            if r_idx > 0 {
                                list7.Barrier(&[group]);
                            }
                            emit_run(&list, run, &mut local);
                        }
                        close_list(&list)?;
                        crate::listguard::execute(&self.copy_queue, &[Some(list.cast()?)]);
                        Ok(())
                    })
                };
                if let Err(e) = sent {
                    fail(format_args!("copies could not be sent on the copy queue ({e})"));
                }
                keep_copy(number, (lease, list));
                copy_work(&local, runs.len());
                crate::submitwork::executed(crate::submitwork::COPY_QUEUE, 1);
                for (idx, val) in local.into_iter().enumerate() {
                    if val != 0 {
                        COPY_COUNTS[idx].fetch_add(val, Ordering::Relaxed);
                    }
                }
                COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
                COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
                return;
            }
            // Reuse the already-open base list for the first fallback run.
            first_list = Some((lease, list));
        }
        for run in &runs {
            let Some((lease, list)) = first_list.take().or_else(|| self.copy_list()) else {
                fail(format_args!("no list for the copy queue"));
            };
            let mut local = [0u64; 2 * COPY_CLASSES];
            // SAFETY: the list's last submission finished; live buffers (the
            // caller keeps them until this one has).
            let sent = unsafe {
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    emit_run(&list, run, &mut local);
                    close_list(&list)?;
                    crate::listguard::execute(&self.copy_queue, &[Some(list.cast()?)]);
                    Ok(())
                })
            };
            if let Err(e) = sent {
                fail(format_args!("copies could not be sent on the copy queue ({e})"));
            }
            keep_copy(number, (lease, list));
            copy_work(&local, 1);
            crate::submitwork::executed(crate::submitwork::COPY_QUEUE, 1);
            for (idx, val) in local.into_iter().enumerate() {
                if val != 0 {
                    COPY_COUNTS[idx].fetch_add(val, Ordering::Relaxed);
                }
            }
            COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
        }
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// copy queue has run everything sent to it so far ([`Host::copy_send`]):
    /// the copy queue's fence signalled behind what it was sent since its
    /// last signal, and a wait on the queue for that value, unless the
    /// queue was told to wait for that much before or the fence has reached
    /// it. Counted ([`COPY_WAITS`]) where the queue was not behind it yet.
    /// Called under the submission lock, as [`Host::copy_send`] is; taken
    /// under the lock of [`Host::copy_waited`], so that whatever any thread
    /// sends to the queue after it returns is behind the copies.
    fn behind_copies(&self, queue: usize) {
        if COPIES_UNSIGNALLED.swap(false, Ordering::Relaxed) {
            let value = self.copy_sent.load(Ordering::Acquire) + 1;
            // SAFETY: our queue and its fence.
            if let Err(e) = unsafe { crate::listguard::signal(&self.copy_queue, &self.copy_fence, value) } {
                fail(format_args!("the copy queue's fence could not be signalled ({e})"));
            }
            self.copy_sent.store(value, Ordering::Release);
            COPY_COUNTS[COPY_SIGNAL_COUNT].fetch_add(1, Ordering::Relaxed);
            crate::submitwork::add(crate::submitwork::SIGNALS, 1);
        }
        let value = self.copy_sent.load(Ordering::Acquire);
        let mut waited = self.copy_waited.lock().unwrap_or_else(|e| e.into_inner());
        if value <= waited[queue] {
            return;
        }
        waited[queue] = value;
        COPY_WAITS[0].fetch_add(1, Ordering::Relaxed);
        // SAFETY: a plain query.
        if completed_or_removed(&self.copy_fence) >= value {
            return;
        }
        // SAFETY: our queue and the copy queue's fence, at a value whose
        // signal is on the copy queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.copy_fence, value) } {
            fail(format_args!("a host queue could not be told to wait for the copy queue ({e})"));
        }
        crate::submitwork::add(crate::submitwork::WAITS, 1);
        COPY_WAITS[1].fetch_add(1, Ordering::Relaxed);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_COPY);
    }

    /// Ahead of submission `number`'s lists and of everything else of it:
    /// the pieces' bytes waiting to go up (`crate::pieces`), on the copy
    /// queue, as the title's pager puts its page mappings on a copy queue of
    /// its own that nothing orders against its other queues. Every host
    /// submission from this one on goes behind them
    /// ([`Host::behind_copies`]).
    ///
    /// A piece's memory is a chunk of a reserved buffer, mapped on the
    /// graphics queue (`crate::sparse`): the mappings of every chunk taken
    /// so far go out first here, which holds those of every copy taken (a
    /// piece takes its chunks before its bytes are queued), and the copy
    /// queue goes behind them ([`Host::copies_behind_tiles`]).
    fn pieces_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("pieces_send");
        let copies = crate::pieces::take();
        if copies.is_empty() {
            return;
        }
        crate::sparse::send(self);
        self.copies_behind_tiles();
        self.copy_send(number, &copies);
        crate::pieces::sent(&copies);
        // Until this submission has finished (it is counted started), whose
        // queue runs behind the copies: the upload memory, and the buffer
        // written (a piece's own buffer is let go when its piece's release
        // has settled, which can be before the copy has run).
        if crate::perf_flags::opt_copy_batch() {
            retire(copies);
        } else {
            for c in copies {
                retire(c.from);
                retire(c.to);
            }
        }
    }

    /// Ahead of submission `number`'s lists: what waits in
    /// `crate::texevents`. The slots showing textures whose memory was
    /// released keep them for the lists that may still read them
    /// (`crate::texevents::linger`), and are made null last here, once
    /// those have finished; one list moves the textures filled again to
    /// the copy state, copies every upload, and moves every texture of the
    /// drain to the shader-read state, where they stay; then the slots the
    /// events wrote are made, but those held on what they showed
    /// (`crate::texevents::hold`); then the held slots whose texture's
    /// copy now runs before every list that may read them, or whose texture
    /// left the registry.
    fn texture_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("texture_send");
        // The mip handles' first: a handle's slots are made again after its
        // texture's copies, under the same holds.
        // The kept textures' look at the card's memory, once a submission.
        crate::mips::submission();
        let ops = crate::mips::take();
        self.mips_send(number, ops);
        let _events = crate::stutter::time(crate::stutter::Work::Events);
        let drain = crate::stutter::time(crate::stutter::Work::Drain);
        let mut mirrors = Vec::new();
        if let Some(mut drained) = crate::texevents::take() {
            mirrors = std::mem::take(&mut drained.mirrors);
            self.texture_drain(number, drained);
        }
        drop(drain);
        let mut slots = crate::stutter::time(crate::stutter::Work::Slots);
        slots.times(mirrors.len());
        for handle in mirrors {
            crate::descriptor::mirror_now(handle);
        }
        drop(slots);
        let mut unheld = crate::stutter::time(crate::stutter::Work::Unheld);
        let due = crate::texevents::due();
        unheld.times(due.len());
        if !due.is_empty() {
            let began = std::time::Instant::now();
            for handle in due {
                crate::descriptor::mirror_now(handle);
                crate::texevents::tried(handle);
            }
            crate::texevents::flips_took(began.elapsed().as_micros() as u64);
        }
        drop(unheld);
        // Last, so that a slot held on a released texture is flipped
        // first: the slots whose released texture no list reads any more.
        let mut released = crate::stutter::time(crate::stutter::Work::Released);
        let over = crate::texevents::lingered(finished());
        released.times(over.len());
        for (handle, hosted) in over {
            // (A slot shows only a texture that was made.)
            if let Some(texture) = hosted.made()
                && crate::descriptor::unmake_shown(handle, texture)
            {
                crate::slotfree::nulled(
                    handle,
                    false,
                    || "a released texture of the registry".to_string(),
                    || "by the end of a linger".to_string(),
                );
                crate::texevents::nulled();
            }
        }
    }

    /// [`Host::texture_send`]'s drain of what the events queued, but for the slots to make
    /// (`mirrors`), which the caller makes after it.
    fn texture_drain(&self, number: u64, drained: crate::texevents::Drained) {
        // Slots showing a texture whose memory was released keep it for
        // the lists that may still read them (`crate::texevents::linger`).
        for (handle, hosted) in drained.unbind {
            crate::texevents::linger(handle, hosted, number);
        }
        if !drained.uploads.is_empty() {
            // (Its textures are the title's streamed ones, named by views
            // in heaps: not tracked per flight.)
            self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
            let read = crate::texevents::shader_read();
            let Some(list) = self.ahead_list() else {
                fail(format_args!("no host list for the texture events' uploads"));
            };
            // Each texture moves once to the copy state and once out of it,
            // however many uploads of it the drain has.
            let mut seen = std::collections::BTreeSet::new();
            // (Each with its texture, made here if neither the texture
            // thread nor a slot needed it yet; one the host had no memory
            // for has no copy and no state.)
            let textures: Vec<(&crate::texevents::Hosted, &ID3D12Resource)> = drained
                .uploads
                .iter()
                .map(|u| &*u.hosted)
                .filter(|h| seen.insert(std::ptr::from_ref(*h) as usize))
                .filter_map(|h| Some((h, h.texture(crate::texevents::Maker::Drain)?)))
                .collect();
            let to_copy: Vec<D3D12_RESOURCE_BARRIER> = textures
                .iter()
                .filter(|(h, _)| h.ready())
                .map(|(_, texture)| transition(texture, read, D3D12_RESOURCE_STATE_COPY_DEST))
                .collect();
            let to_read: Vec<D3D12_RESOURCE_BARRIER> =
                textures.iter().map(|(_, texture)| transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
            // SAFETY: the list's last submission finished; live textures and
            // upload buffers (retired below, held by the drain until then),
            // footprints inside them. Sent with the other sends ahead
            // ([`Host::ahead_send`]).
            unsafe {
                if !to_copy.is_empty() {
                    list.ResourceBarrier(&to_copy);
                }
                for upload in &drained.uploads {
                    let Some((buffer, copies)) = upload.copies() else { continue };
                    let Some(texture) = upload.hosted.made() else { continue };
                    // Only a real copy can release a failed descriptor's
                    // retry mark. The next poll holds this same submission lock.
                    if !copies.is_empty() {
                        upload.hosted.note_content_copy();
                    }
                    for (subresource, footprint) in copies {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                }
                if !to_read.is_empty() {
                    list.ResourceBarrier(&to_read);
                }
            }
            for (h, _) in &textures {
                h.set_sent(number);
            }
        }
        // Until this submission has finished (it is counted started).
        for upload in drained.uploads {
            if let Some(buffer) = upload.buffer() {
                retire(buffer);
            }
        }
    }

    /// [`Host::texture_send`]'s part for the mip handles (`crate::mips`):
    /// one list makes their queued uploads and card copies in the order
    /// they were queued, each texture moved to the copy state it needs
    /// (destination, or source for a card copy) from the state the last op
    /// left it in (one never drained is in the copy-destination state, one
    /// drained in its resting state, `crate::texevents::Hosted::rest`), and
    /// every texture of the list to its resting state at its end. A texture
    /// that became a handle's
    /// is recorded as copied ahead of this submission, becomes the handle's
    /// entry if it waited behind it (`crate::texevents::handle_shows`:
    /// exchanged while no drain had sent it), and the slots
    /// showing the handle are made again ([`crate::texevents::hold`] keeps
    /// each on its old texture until the new one's copies run before every
    /// list that can read it).
    fn mips_send(&self, number: u64, ops: Vec<crate::mips::Op>) {
        use crate::mips::Op;
        use crate::texevents::Hosted;
        if ops.is_empty() {
            return;
        }
        let _zone = larp_tracy::zone!("mips: the handles' copies");
        let _timed = crate::stutter::time(crate::stutter::Work::Textures);
        struct Seen {
            hosted: std::sync::Arc<Hosted>,
            texture: ID3D12Resource,
            /// The state the drain finds it in.
            state: D3D12_RESOURCE_STATES,
            /// What making it here took (counted with `LARP_STUTTER`).
            made_us: u64,
        }
        // (A texture the host had no memory for has no copy and no state.)
        let mut seen: Vec<Seen> = Vec::new();
        let mut index: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        let find = |hosted: &std::sync::Arc<Hosted>| -> Option<usize> {
            let name = std::sync::Arc::as_ptr(hosted) as usize;
            if let Some(&i) = index.get(&name) {
                return Some(i);
            }
            let making = (crate::stutter::on() && hosted.made().is_none()).then(std::time::Instant::now);
            let texture = hosted.texture(crate::texevents::Maker::Drain)?.clone();
            let made_us = making.map_or(0, |m| m.elapsed().as_micros() as u64);
            if making.is_some() {
                crate::stutter::add(crate::stutter::Work::Making, made_us);
            }
            let state = if hosted.ready() { hosted.rest() } else { D3D12_RESOURCE_STATE_COPY_DEST };
            seen.push(Seen { hosted: hosted.clone(), texture, state, made_us });
            index.insert(name, seen.len() - 1);
            Some(seen.len() - 1)
        };
        self.graphics_send(crate::queues::SEND_MIP_HANDLES, |_| false);
        // With `LARP_SUBMIT_MIPS_AHEAD` into the list of the sends ahead
        // ([`Host::ahead_list`]), sent once by [`Host::ahead_send`] before
        // every list of the submission: after the uploads into texture
        // objects (other textures, `Host::object_send`) and before the
        // drain's uploads ([`Host::texture_drain`]), as this list ran
        // before; without, a list and an `ExecuteCommandLists` of its own.
        let own = if crate::submitwork::mips_ahead() {
            None
        } else {
            let Some(small) = self.small_list() else {
                fail(format_args!("no host list for the mip handles' copies"));
            };
            Some(small)
        };
        let list = match &own {
            Some((_, list)) => list.clone(),
            None => match self.ahead_list() {
                Some(list) => list,
                None => fail(format_args!("no host list for the mip handles' copies")),
            },
        };
        if own.is_some() {
            crate::cardzones::layer(&list, true, "layer: mip handles' copies");
        }
        let recording = crate::stutter::time(crate::stutter::Work::Recording);
        // The textures first (made here where none needed them yet), so that what they are moved to
        // is known ahead of the copies (`crate::copyorder`).
        let steps = crate::copyorder::steps(
            ops.iter().map(|op| match op {
                Op::Upload { into, .. } => crate::copyorder::Asked::Upload(into),
                Op::Copy { from, into, .. } => crate::copyorder::Asked::Copy { from, into },
                Op::Shows { hosted, .. } => crate::copyorder::Asked::Shown(hosted),
            }),
            find,
        );
        let mut shows = Vec::new();
        let mut buffers = Vec::new();
        for op in &ops {
            match op {
                Op::Upload { buffer, .. } => buffers.push(buffer.clone()),
                Op::Copy { .. } => {}
                Op::Shows { handle, hosted } => shows.push((*handle, hosted.clone())),
            }
        }
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints and
        // subresources inside them.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                use crate::copyorder::Step;
                let copy = |to: &ID3D12Resource, subresource: u32, from: &D3D12_TEXTURE_COPY_LOCATION| {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(to),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, from, None);
                };
                let mut barriers = Vec::new();
                let mut states: Vec<D3D12_RESOURCE_STATES> = seen.iter().map(|s| s.state).collect();
                crate::copyorder::groups(
                    &mut states,
                    &steps,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    |moves, range| {
                        if !moves.is_empty() {
                            barriers.clear();
                            barriers.extend(moves.iter().map(|&(i, before, after)| transition(&seen[i].texture, before, after)));
                            list.ResourceBarrier(&barriers);
                        }
                        for at in range {
                            match (&ops[at], steps[at]) {
                                (Op::Upload { buffer, copies, .. }, Some(Step::Upload(into))) => {
                                    for &(subresource, footprint) in copies {
                                        let from = D3D12_TEXTURE_COPY_LOCATION {
                                            pResource: std::mem::transmute_copy(buffer),
                                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                                        };
                                        copy(&seen[into].texture, subresource, &from);
                                    }
                                }
                                (Op::Copy { subresources, .. }, Some(Step::Copy { from, into })) => {
                                    for &(source, destination) in subresources {
                                        let from = D3D12_TEXTURE_COPY_LOCATION {
                                            pResource: std::mem::transmute_copy(&seen[from].texture),
                                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: source },
                                        };
                                        copy(&seen[into].texture, destination, &from);
                                    }
                                }
                                _ => {}
                            }
                        }
                    },
                );
                barriers.clear();
                barriers.extend(
                    seen.iter()
                        .zip(&states)
                        .filter(|(s, state)| **state != s.hosted.rest())
                        .map(|(s, state)| transition(&s.texture, *state, s.hosted.rest())),
                );
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                if own.is_some() {
                    crate::cardzones::layer_close(&list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        close_list(&list)?;
                        crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                        Ok(())
                    })?;
                }
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the mip handles' copies could not be sent ({e})"));
        }
        drop(recording);
        let showing = crate::stutter::time(crate::stutter::Work::Showing);
        for s in &seen {
            s.hosted.drained();
        }
        // (By texture: what making it here took, for those it took any.)
        let made: std::collections::HashMap<usize, u64> =
            seen.iter().filter(|s| s.made_us > 0).map(|s| (std::sync::Arc::as_ptr(&s.hosted) as usize, s.made_us)).collect();
        for (handle, hosted) in &shows {
            hosted.set_sent(number);
            // One exchanged with no drain's copies behind it waited behind
            // the handle's entry: it is the entry from here on, before the
            // handle's slots are made again below.
            if crate::texevents::handle_sent(*handle, hosted)
                && let Some(&us) = made.get(&(std::sync::Arc::as_ptr(hosted) as usize))
            {
                crate::stutter::add(crate::stutter::Work::Behind, us);
            }
            // A loaded handle's upload is on the queue ahead of anything
            // sent from here on (`crate::mips::level_image`): in the sends
            // ahead, once those are on the queue ([`Host::ahead_send`]);
            // until then a level is read from its upload memory.
            if own.is_some() {
                crate::mips::sent(*handle);
            } else {
                MIPS_SENT_AHEAD.with(|m| m.borrow_mut().push(*handle));
            }
        }
        drop(showing);
        drop(list);
        match own {
            Some(small) => {
                crate::submitwork::executed(crate::queues::GRAPHICS, 1);
                crate::submitwork::add(crate::submitwork::AHEAD_LISTS, 1);
                crate::submitwork::add(crate::submitwork::MIPS_OWN, 1);
                keep_small(number, small, Vec::new());
                self.card_sent(crate::queues::GRAPHICS);
            }
            // (Kept with the sends ahead until the submission has finished.)
            None => crate::submitwork::add(crate::submitwork::MIPS_AHEAD, 1),
        }
        // Until this submission has finished (it is counted started).
        for buffer in buffers {
            retire(buffer);
        }
        drop(seen);
        drop(ops);
        let _showing = crate::stutter::time(crate::stutter::Work::Showing);
        for (handle, _) in shows {
            let slots = crate::texevents::slots_showing(handle);
            crate::mips::remade(slots.len() as u64);
            for slot in slots {
                crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
            }
        }
    }

    /// Ahead of submission `number`'s lists: the uploads of
    /// `crate::texevents` into title texture objects' host copies (the
    /// video planes). One list takes each texture from the layouts the
    /// lists submitted so far left it in to the copy destination layout
    /// where those do not hold a copy's write (`crate::barriers::bracket`),
    /// copies every upload in event order, and takes it back.
    fn object_send(&self) {
        let _zone = larp_tracy::zone!("object_send");
        let uploads = crate::texevents::take_objects();
        if uploads.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_OBJECT_TEXTURES, |t| uploads.iter().any(|u| t.textures.contains_key(&(std::sync::Arc::as_ptr(&u.host) as usize))));
        // Each texture is taken once to the copy layout and once out of it.
        let mut seen = std::collections::BTreeSet::new();
        let mut to_copy = Vec::new();
        let mut back = Vec::new();
        for u in &uploads {
            if !seen.insert(std::sync::Arc::as_ptr(&u.host) as usize) {
                continue;
            }
            let (there, from) = crate::barriers::bracket(&u.host, crate::barriers::ACCESS_COPY_DEST);
            to_copy.extend(there);
            back.extend(from);
        }
        let Some(list) = self.ahead_list() else {
            fail(format_args!("no host list for the texture events' uploads into texture objects"));
        };
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints
        // inside them. Sent with the other sends ahead ([`Host::ahead_send`]).
        unsafe {
            crate::barriers::record_textures(&list, &to_copy);
            for u in &uploads {
                for &(subresource, footprint) in &u.copies {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&u.host.texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&u.buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
            }
            crate::barriers::record_textures(&list, &back);
        }
        // Until this submission has finished (it is counted started).
        for u in uploads {
            retire(u.buffer);
            retire(u.host);
        }
    }

    /// Lists of ours just went to host queue `queue`: the clock's signal
    /// goes behind them, and that queue's idle stretch, if one was under
    /// way, ends here, with the card's if the other queue was idle too
    /// ([`CARD_CLOCK_US`]).
    fn card_sent(&self, queue: usize) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let _host = crate::submitzones::within(crate::submitzones::Kind::Host);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sent[queue] += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { crate::listguard::signal(&self.queues[queue], &clock.fences[queue], state.sent[queue]) };
        if state.idle[queue].take().is_some() {
            if let Some((since, worked_then)) = state.none.take() {
                CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
                CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
            }
            clock_both(&mut state);
        }
        drop(state);
        clock.sent[queue].notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: off; the compare pass could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let source = CARD_COMPARE_WIDE;
        // SAFETY: the source and names live through the call; the out
        // pointer is ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::s!("card compare"),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = compiled {
            if let Some(errors) = errors {
                let text = unsafe {
                    std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    )
                };
                tracing::warn!("card compare: its shader did not compile: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let code = code.ok_or_else(windows::core::Error::empty)?;
        let list = || self.own_pair().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission.
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(Pool::ReadBack, RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let root = card_compare_root_signature(&self.device)?;
        // SAFETY: the blob's own bytes.
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            })?;
            Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                fetch: list()?,
                root,
                pso,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                fetched_used: 0,
                taken: 0,
                out: 0,
                inflight: if inflight_fetch() { self.make_card_inflight(RESULTS) } else { None },
            })
        }
    }

    /// [`CardInflight`] for `results` bytes of the compare's results; `None`
    /// (and the old fetch) if the shader or the memory cannot be had.
    fn make_card_inflight(&self, results: u64) -> Option<CardInflight> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let made = (|| -> windows::core::Result<CardInflight> {
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: the source and names live through the call; the out
            // pointer is ours.
            unsafe {
                D3DCompile(
                    CARD_FETCH.as_ptr().cast(),
                    CARD_FETCH.len(),
                    windows::core::s!("card fetch in flight"),
                    None,
                    None,
                    windows::core::s!("main"),
                    windows::core::s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let slots = inflight_slots(INFLIGHT_FETCH_BYTES);
            let (table, table_data) =
                self.shared_buffer(Pool::ReadBack, 4 + results).ok_or_else(windows::core::Error::empty)?;
            name(&table, || "card fetch in flight: tickets".into());
            let fetched_bytes = u64::from(slots) * INFLIGHT_SLOT;
            let (fetched, fetched_data) =
                self.shared_buffer(Pool::ReadBack, fetched_bytes).ok_or_else(windows::core::Error::empty)?;
            name(&fetched, || "card fetch in flight: pieces".into());
            // SAFETY: the mapping holds the counter; nothing of ours ran
            // on the card with it yet.
            unsafe { table_data.cast::<u32>().write_volatile(0) };
            let root = card_fetch_root_signature(&self.device)?;
            // SAFETY: the blob's own bytes.
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                Ok(CardInflight {
                    root,
                    pso,
                    table: (table, table_data as usize, 4 + results),
                    fetched: (fetched, fetched_data as usize, slots),
                    landed: 0,
                    brought: Vec::new(),
                })
            }
        })();
        match made {
            Ok(inflight) => {
                tracing::debug!(
                    slots = inflight.fetched.2,
                    "card copies' pieces: flagged ones are fetched inside their flights"
                );
                Some(inflight)
            }
            Err(e) => {
                tracing::warn!(error = %e, "card copies' pieces: no fetch inside flights; they are fetched after their flight lands");
                None
            }
        }
    }

    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`late`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `crate::shadow`'s notes on the relay).
    fn card_before(&self, runs: &[&HostList], flown: bool) -> Option<CardPlan> {
        let _zone = larp_tracy::zone!("card_before: copies in the card's memory up");
        use std::sync::Arc;
        // The ranges this submission's shaders may write, per copy.
        let mut declared: Vec<(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)> = Vec::new();
        for list in runs {
            for step in &list.deferred().copies {
                if let Step::GpuWrite(shadow, address, len) = step
                    && shadow.carded()
                {
                    let range = (*address, *address + *len);
                    match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                        Some((_, ranges)) => {
                            if !ranges.contains(&range) {
                                ranges.push(range);
                            }
                        }
                        None => declared.push((shadow.clone(), vec![range])),
                    }
                }
            }
            // What the list's card copies write ([`copy_late`]).
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                if !shadow.carded() {
                    continue;
                }
                let range = (*address, *address + *len);
                match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    Some((_, ranges)) => {
                        if !ranges.contains(&range) {
                            ranges.push(range);
                        }
                    }
                    None => declared.push((shadow.clone(), vec![range])),
                }
            }
        }
        // The compute flights in the air the sends below go behind
        // ([`Host::graphics_send`]): the newest, and the host copies they
        // name (`None`: one of them is not known). Taken before the order of
        // the queue is held, which the line's lock must not be taken under.
        let air = self
            .flights(crate::queues::COMPUTE, 0, |flights, waited| {
                let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
                let latest = live.last()?.0;
                let mut named: Option<FastSet<usize>> = Some(FastSet::default());
                for (_, t) in &live {
                    match (t, named.as_mut()) {
                        (Some(t), Some(n)) => n.extend(
                            t.held.iter().chain(t.reads.keys()).chain(t.writes.keys()).chain(t.steps.keys()).chain(t.card.iter()).copied(),
                        ),
                        _ => named = None,
                    }
                }
                Some((latest, named))
            })
            .flatten();
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let mut order = late().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let sent_as = match order.as_mut() {
            Some(order) => {
                **order += 1;
                **order
            }
            None => 0,
        };
        let mut dirty = crate::shadow::card_dirty(sent_as);
        // The submission's copies between host copies ([`copy_late`],
        // [`refresh_late`]).
        let copies = CARD_COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if declared.is_empty() && dirty.is_empty() && copies.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for (shadow, _) in &declared {
            if shadow.card_make_before(|size| {
                let before = self.uav_buffer(Pool::Copies, crate::shadow::card_hash_bytes(size))?;
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                whole.push(shadow.clone());
                if !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        // The sends below behind the compute flights in the air, and
        // marked for the compute queue's lists ([`Host::sends_signal`]).
        if !dirty.is_empty() || !copies.is_empty() {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        if let Some((latest, named)) = &air
            && (!dirty.is_empty() || !copies.is_empty())
        {
            let key = |s: &Arc<crate::shadow::Shadow>| Arc::as_ptr(s) as usize;
            let touches = named.as_ref().is_none_or(|n| {
                dirty.iter().map(|(s, _)| key(s)).any(|k| n.contains(&k))
                    || copies.iter().any(|c| n.contains(&key(&c.src)) || n.contains(&key(&c.dst)))
            });
            let why = if touches { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, *latest, why) && !touches {
                crate::queues::untold_send(crate::queues::SEND_COPIES);
            }
        }
        // A copy between host copies may write or read a buffer the copy
        // queue was sent bytes for (a taken buffer's copy, a buffer
        // object's): the graphics queue, which runs them, goes behind
        // those first, as the submission's lists do.
        if !copies.is_empty() {
            self.behind_copies(crate::queues::GRAPHICS);
        }
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let (allocator, list) = &sync;
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        crate::listguard::reset(allocator)?;
                        crate::listguard::opened(list, allocator);
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: card copies brought up to date");
                    let copies = |shadow: &crate::shadow::Shadow, staging: &ID3D12Resource, ranges: &[(usize, usize)]| {
                        for &(a, b) in ranges {
                            list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            crate::shadow::CARD_STATS[0].fetch_add((b - a) as u64, Ordering::Relaxed);
                        }
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                    };
                    // All copies first, then one barrier, then all passes.
                    let mut barriers = Vec::new();
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        copies(shadow, staging, ranges);
                        if before.is_some() && !ranges.is_empty() {
                            barriers.push(transition(
                                &shadow.buffer,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                            ));
                        }
                    }
                    if !barriers.is_empty() {
                        list.ResourceBarrier(&barriers);
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((_, before, size)) = shadow.card_sides() else {
                            continue;
                        };
                        let Some(before) = before else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in one run): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        list.SetComputeRootSignature(&work.root);
                        list.SetPipelineState(&work.pso);
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                        let runs: Vec<crate::shadow::CardSpan> = if whole.iter().any(|s| Arc::ptr_eq(s, shadow)) {
                            vec![shadow.card_run(0, usize::MAX)]
                        } else {
                            ranges.iter().map(|&(a, b)| shadow.card_run(a, b)).collect()
                        };
                        CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                        CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                        for run in runs {
                            let constants = [run.first, run.skew, size as u32, run.pieces, 0, 0];
                            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                            list.Dispatch(run.pieces, 1, 1);
                        }
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        close_list(&list)?;
                        crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        // Behind the send-up, in a list of their own (every buffer starts
        // it in the common state and is in one state there: a copy's
        // source, or its destination): the copies between host copies,
        // behind the flights' shader writes (the graphics queue's by its
        // order, the compute queue's by the wait above), ahead of the
        // submission's lists.
        if !copies.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for copies between host copies on the card"));
            };
            let (allocator, list) = &sync;
            // SAFETY: as for the send-up's list; the ranges lie in the
            // buffers (checked when they were planned).
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        crate::listguard::reset(allocator)?;
                        crate::listguard::opened(list, allocator);
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: copies between card copies");
                    for c in &copies {
                        list.CopyBufferRegion(&c.dst.buffer, c.to, &c.src.buffer, c.from, c.len);
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        close_list(&list)?;
                        crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("copies between host copies on the card could not be sent ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        // The copies' buffers live until the flight lands.
        let held: Vec<Arc<crate::shadow::Shadow>> = copies.into_iter().flat_map(|c| [c.src, c.dst]).collect();
        drop(order);
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).chain(held).collect(),
            lists: used,
            sent_as,
            inflight: false,
            inflight_landed: 0,
        };
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = work.taken;
        for (shadow, ranges) in &declared {
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                let compared = twin && u64::from(at + span.pieces) * 4 <= work.differs.2;
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (from, to),
                    span,
                    at,
                    compared,
                });
                if compared {
                    at += span.pieces;
                }
            }
        }
        work.taken = at;
        if plan.ranges.iter().any(|r| r.compared) {
            let Some(check) = work.check.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    crate::listguard::reset(allocator)?;
                    crate::listguard::opened(list, allocator);
                    list.Reset(allocator, None)?;
                    crate::cardzones::layer(list, false, "layer: compare of card copies");
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    list.SetComputeRootSignature(&work.root);
                    list.SetPipelineState(&work.pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    for r in plan.ranges.iter().filter(|r| r.compared) {
                        let Some((_, Some(before), size)) = r.shadow.card_sides() else {
                            continue;
                        };
                        let store = flown;
                        let constants = [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, if store { 2 } else { 1 }];
                        list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                        list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.Dispatch(r.span.pieces, 1, 1);
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                    }
                    // The fetch inside the flight (`inflight_fetch`): behind
                    // every compare of the list, the pieces they flagged go
                    // to slots in the PC's memory.
                    if flown && let Some(inflight) = &work.inflight {
                        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                    pResource: std::mem::ManuallyDrop::new(None),
                                }),
                            },
                        }]);
                        list.SetComputeRootSignature(&inflight.root);
                        list.SetPipelineState(&inflight.pso);
                        list.SetComputeRootUnorderedAccessView(2, work.differs.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, inflight.table.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(4, inflight.fetched.0.GetGPUVirtualAddress());
                        let mut every = true;
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let Some((_, Some(_), size)) = r.shadow.card_sides() else {
                                every = false;
                                continue;
                            };
                            let groups = r.span.pieces.clamp(1, 65535);
                            let constants =
                                [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, inflight.landed, inflight.fetched.2, groups];
                            list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.Dispatch(groups, 1, 1);
                        }
                        plan.inflight = every;
                        plan.inflight_landed = inflight.landed;
                    }
                    crate::cardzones::layer_close(list);
                    close_list(&list)?;
                    list.cast()
                })()
            };
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((true, check));
        }
        work.out += 1;
        Some(plan)
    }

    /// With [`late`]: whether the compare's result area is half taken by
    /// plans in the air. It starts from the beginning only when no plan is
    /// out, so the caller lets the flights land first.
    fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| u64::from(work.taken) * 8 > work.differs.2)
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    fn card_done(&self, plan: CardPlan) {
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            if check { work.check.push(list) } else { work.sync.push(list) }
        }
        work.out = work.out.saturating_sub(1);
        // With the relay other plans may be on the card, their results
        // not read yet: the area starts again only when none is out.
        if !late() || work.out == 0 {
            work.taken = 0;
        }
    }

    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let list = self.own_pair()?;
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                fence,
                event,
                sent: 0,
                buffer: None,
                used: 0,
            })
        }
    }

    /// Copies subresources of `texture` (in a state a copy reads, with no
    /// move) into a read-back buffer at their footprints (`parts`, offsets
    /// from the buffer's start; `total` its bytes), on the graphics queue
    /// behind everything sent to it so far, with a list, a fence and an
    /// event of the layer's own (one such read at a time), and waits for it:
    /// the buffer's bytes. The layer's fences and submission numbers are
    /// not touched; the card's clock hears of the list as of any of ours.
    /// For `crate::mips::level_image`, on the thread that asks.
    pub(crate) fn read_now(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
    ) -> Option<Vec<u8>> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        // SAFETY: D3D12 objects and an event handle, used under the lock.
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let _zone = larp_tracy::zone!("mips: a level read back");
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            let list = self.own_pair()?;
            // SAFETY: plain objects of our own.
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(Pool::ReadBack, total)?;
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        // SAFETY: the list's last run was waited for under this lock; a live
        // texture and buffer, footprints inside the buffer, subresources of
        // the texture; the fence and the event are ours.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                crate::listguard::reset(allocator)?;
                crate::listguard::opened(list, allocator);
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                close_list(&list)?;
                let graphics = &self.queues[crate::queues::GRAPHICS];
                crate::listguard::execute(&graphics, &[Some(list.cast::<ID3D12CommandList>()?)]);
                crate::listguard::signal(&graphics, fence, sent)?;
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let _waiting = larp_tracy::zone!("wait: the card (a level read back)");
                wait_card(event, "a level read back");
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, "mips: a level could not be read back from the card");
            return None;
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        let written = D3D12_RANGE::default();
        // SAFETY: a read-back buffer of `total` bytes the card has written
        // and finished with; mapped for reading, copied, unmapped with
        // nothing written.
        unsafe {
            buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), total as usize).to_vec();
            buffer.Unmap(0, Some(&raw const written));
            Some(bytes)
        }
    }

    /// [`late`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up.
    ///
    /// With [`inflight_fetch`] the pieces are first looked for where the
    /// flights' own compare lists put them ([`Host::relay_card_inflight`]);
    /// only a landing that cannot take them from there fetches, as here.
    fn relay_card_back(&self, plans: &[&CardPlan], fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: card copies back");
        if inflight_fetch() {
            let landed = self.relay_card_inflight(plans);
            inflight_tickets_landed(plans);
            if landed {
                return;
            }
        }
        let differs = {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let Some((differs, dwords)) = differs {
            // SAFETY: the mapping of the results. The compares of these
            // plans have run, and their dwords are given to no other plan
            // before these are done with (`card_done`).
            let differs = unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) };
            let mut seen = std::collections::HashSet::new();
            for plan in plans {
                let flags: Vec<(usize, u32, bool)> = plan
                    .ranges
                    .iter()
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| d != 0);
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, flagged)
                        })
                    })
                    .collect();
                let fetched = flagged_pieces(&flags);
                for r in &plan.ranges {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        if !fetched.contains(&(copy, r.span.first + p)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && seen.insert((copy, lo, hi)) {
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        if pieces.is_empty() {
            if inflight_fetch() {
                // The next merge may be of a flight in the air now, with
                // bytes from when it ran: only sends up to these plans' are
                // older than it.
                if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
                    crate::shadow::relay_fetched(last);
                }
                return;
            }
            // Nothing to fetch: every send so far is older than the next fetch.
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            return;
        }
        if inflight_fetch() {
            INFLIGHT_STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory"));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        f.used = coarse_ms();
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let waiting = std::time::Instant::now();
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                crate::listguard::reset(&allocator)?;
                crate::listguard::opened(&list, &allocator);
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in &pieces {
                    list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                }
                close_list(&list)?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                // In the order of the graphics queue, where every send
                // goes: the sends of title bytes so far are ahead of this
                // fetch, every later one behind it. Behind the compute
                // queue's work sent so far too: the copies it reads may be
                // written there; and the compute queue's lists sent after it
                // go behind it ([`Host::behind_fetch`]), so it never reads
                // a piece a later flight is writing.
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                let graphics = &self.queues[crate::queues::GRAPHICS];
                self.order(
                    crate::queues::GRAPHICS,
                    self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire),
                    crate::queues::WHY_SEND,
                );
                crate::listguard::execute(&graphics, &lists);
                crate::listguard::signal(&graphics, &fence, sent)?;
                {
                    let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
                    let told = mark.as_ref().map_or(0, |m| m.told);
                    *mark = Some(FetchMark { fence: fence.clone(), value: sent, told });
                }
                let after = *order;
                drop(order);
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let waiting = larp_tracy::zone!("wait: the card (card copies fetched)");
                wait_card(event, "the relay's fetch of card copies");
                drop(waiting);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})")),
        };
        // This fetch may bring bytes of flights in the air now: their own
        // slots are older than what it puts in the CPU's side there
        // (`relay_card_inflight`). Sends up to `after` are numbered, and the
        // submission numbered `after` may not have its lists on the queue
        // yet; every one before it has (the submission lock).
        if inflight_fetch()
            && after > 1
            && let Some(inflight) = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|w| w.inflight.as_mut())
        {
            inflight.brought.extend(pieces.iter().map(|(shadow, lo, hi, _)| (shadow.clone(), *lo, *hi, after - 1)));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        // The pieces' guards opened together, copy by copy, before any is
        // put back.
        for chunk in pieces.chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
            chunk[0].0.opening(chunk.iter().map(|(_, lo, hi, _)| (*lo, *hi - *lo)));
        }
        let mut title = Vec::new();
        let mut written = 0;
        for (shadow, lo, hi, at) in &pieces {
            // SAFETY: the mapping of the fetched bytes, `total` of them;
            // the copy into it has run.
            let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
            let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
            written += merged;
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        // Sends up to `after` are of no use to any later merge; with the
        // fetch inside flights only those up to these plans' are
        // (`fallback_fetched_mark`).
        let landed = plans.iter().map(|p| p.sent_as).max();
        crate::shadow::relay_fetched(fallback_fetched_mark(inflight_fetch(), after, landed));
    }

    /// [`Host::relay_card_back`] with [`inflight_fetch`]: the pieces these
    /// plans' compares flagged are taken from the slots their own compare
    /// lists copied them to ([`CARD_FETCH`]) and merged, plan by plan in the
    /// line's order, with no list or wait of ours. `false` (nothing merged)
    /// if any plan cannot land so; the caller then lands them all the old
    /// way, as without the switch.
    ///
    /// The merge's "fetched after" (`Shadow::card_merge_relay`) is the
    /// plan's own `sent_as`. `QUEUE_ORDER` is raised only in
    /// `Host::card_before`, under the submission lock, and that lock is held
    /// until the submission's lists and its compare's list are on the queue
    /// behind its sync list: so when the compare's list ran, the card had
    /// received exactly the sends 1..=`sent_as` of title bytes and no later
    /// one, which is what the merge's skip of later sends asks. (The old
    /// fetch, by contrast, ran whenever it reached the queue, and took the
    /// count at its own ExecuteCommandLists.)
    ///
    /// When a landing goes the old way instead, all of it does: a fetch the
    /// old way brings the card's bytes as they are now, newer than the slots
    /// of plans in the air then, and merging an older slot after it would
    /// put a flight's bytes back over a later flight's. For the same reason
    /// the bytes such a fetch brought (`CardInflight::brought`) are left
    /// out of the slots of flights whose lists were on the queue ahead of
    /// it: the CPU's side holds what the card held after them there. The
    /// rest of their slots is merged, newer than anything merged there
    /// before. (Left out whole, a flight sent before such a fetch would have
    /// had to land the old way, its fetch taking a later count still: one
    /// overflow kept every landing on the old way while flights were in
    /// the air.) Plans land in the line's order, each plan's slot as it was
    /// right behind its own lists, so every merge here is of bytes at least
    /// as new as the CPU's side holds.
    ///
    /// shortcut: all or nothing per landing, and a plan whose pieces overflow
    /// the slots lands the old way for all its pieces, not only the ones
    /// left out.
    fn relay_card_inflight(&self, plans: &[&CardPlan]) -> bool {
        let _zone = larp_tracy::zone!("relay: card copies fetched in flight");
        use std::sync::Arc;
        type Piece = (Arc<crate::shadow::Shadow>, usize, usize, usize, u64);
        let mut pieces: Vec<Piece> = Vec::new();
        {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            let Some(work) = work.as_ref() else {
                return false;
            };
            let Some(inflight) = &work.inflight else {
                return false;
            };
            let dwords = (work.differs.2 / 4) as usize;
            // SAFETY: the mappings of the results and the tickets. The
            // compares and fetches of these plans have run, and their dwords
            // are given to no other plan before these are done with
            // (`card_done`).
            let (differs, table) = unsafe {
                (
                    std::slice::from_raw_parts(work.differs.1 as *const u32, dwords),
                    std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords),
                )
            };
            let slots = inflight.fetched.2;
            for plan in plans {
                if plan.ranges.is_empty() {
                    continue;
                }
                if !plan.inflight || plan.ranges.iter().any(|r| !r.compared) {
                    return false;
                }
                // Pieces (copy, number) the compare flagged, with their ticket.
                let mut tickets: std::collections::HashMap<(usize, u32), u32> = std::collections::HashMap::new();
                let mut flags: Vec<(usize, u32, bool)> = Vec::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let at = (r.at + p) as usize;
                        let (Some(&flag), Some(&entry)) = (differs.get(at), table.get(at)) else {
                            return false;
                        };
                        if flag != 0 {
                            if entry == INFLIGHT_NONE {
                                return false;
                            }
                            if !inflight_gets_slot(entry, plan.inflight_landed, slots) {
                                INFLIGHT_STATS[2].fetch_add(1, Ordering::Relaxed);
                                return false;
                            }
                            tickets.insert((copy, r.span.first + p), entry);
                        }
                        flags.push((copy, r.span.first + p, flag != 0));
                    }
                }
                let fetched = flagged_pieces(&flags);
                let mut seen = std::collections::HashSet::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let piece = r.span.first + p;
                        if !fetched.contains(&(copy, piece)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo >= hi || !seen.insert((copy, lo, hi)) {
                            continue;
                        }
                        let from = inflight_piece_from(&r.span, p);
                        let Some(&k) = tickets.get(&(copy, piece)) else {
                            return false;
                        };
                        if lo < from || (hi - from) as u64 > INFLIGHT_SLOT {
                            return false;
                        }
                        let slot = inflight.fetched.1 + (k % slots) as usize * INFLIGHT_SLOT as usize;
                        // Bytes a fetch the old way brought after this flight ran.
                        let newer: Vec<(usize, usize)> = inflight
                            .brought
                            .iter()
                            .filter(|b| b.3 >= plan.sent_as && Arc::ptr_eq(&b.0, &r.shadow) && b.1 < hi && b.2 > lo)
                            .map(|b| (b.1, b.2))
                            .collect();
                        for (a, b) in crate::shadow::outside(lo, hi, newer) {
                            pieces.push((r.shadow.clone(), a, b, slot + (a - from), plan.sent_as));
                        }
                    }
                }
            }
        }
        // Outside the lock: no slot of these plans is written over before
        // their tickets are landed (`inflight_tickets_landed`, after this).
        let mut title = Vec::new();
        let (mut written, mut bytes) = (0, 0u64);
        for (shadow, lo, hi, at, after) in &pieces {
            // SAFETY: inside the mapping of the slots (checked above); the
            // copy into it ran in the plan's flight, which the card has run.
            let gpu = unsafe { std::slice::from_raw_parts(*at as *const u8, hi - lo) };
            written += shadow.card_merge_relay(*lo, gpu, *after, &mut title);
            bytes += (hi - lo) as u64;
        }
        for plan in plans {
            for r in &plan.ranges {
                crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
            }
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        INFLIGHT_STATS[0].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        INFLIGHT_STATS[1].fetch_add(bytes, Ordering::Relaxed);
        // The next merge is of a later plan, or a fetch the old way sent now.
        if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
            crate::shadow::relay_fetched(last);
        }
        true
    }

    /// [`late`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    fn relay_land(&self, items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: land flights");
        let landing = std::time::Instant::now();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayLand);
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    // A removed device's fences read as reached (vkd3d-proton
                    // with its fault report and breadcrumbs off), so these are
                    // every flight the line held, the ones the card finished
                    // before the fault among them: which one it stood in is
                    // not known here, so all are named. (With the fault
                    // report on, fences stay blocked and the wait for the
                    // first unfinished flight names it, [`wait_card`].)
                    say_flights(&flights, "landing at the removal", 3, true);
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs) + &crate::listguard::recent(),
                        last_notes(&runs)
                    ));
                }
                let plans: Vec<&CardPlan> = flights.iter().filter_map(|f| f.card.as_ref()).collect();
                self.relay_card_back(&plans, fetch);
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                relay_hand_back(&back);
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    release(flight);
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        let mut last = 0;
        let mut landed = Vec::new();
        for item in items {
            match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    for (run, &i) in flight.order.iter().enumerate() {
                        crate::cardzones::layers_landed(&mut flight.layers, run, flight.sent_at);
                        read_backs(flight.lists[i].host());
                        crate::cardzones::landed(flight.queue, flight.lists[i].host(), flight.sent_at);
                    }
                    crate::cardzones::layers_landed(&mut flight.layers, usize::MAX, flight.sent_at);
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    landed.push((flight.lists, flight.order));
                }
                Late::Write(at, what, bytes, _) => what.write(at as *mut u8, bytes),
                Late::Signal(fence, value) => crate::fence::set(fence as crate::object::This, value),
            }
        }
        if last > 0 {
            FINISHED.store(last, Ordering::Release);
            presents_landed(last);
        }
        self.log_messages();
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                by_copy,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                ..
            } = &mut *line;
            if !landed.is_empty() {
                let at = std::time::Instant::now();
                kept.extend(landed.into_iter().map(|(lists, order)| (at, lists, order)));
                let waiting: usize = kept.iter().map(|(_, lists, _)| lists.len()).sum();
                LAND_STATS[0].fetch_max(waiting as u64, Ordering::Relaxed);
            }
            in_hand.clear();
            // What is still in the air, from the flights that are.
            written.clear();
            by_copy.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            let mut copy_ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.extend(r.iter().copied());
                        copy_ranges.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    ranges.extend(flight.backs.iter().copied());
                    copy_ranges.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    for (owner, a, b) in closed_in_line(&flight.closed) {
                        ranges.push((a, b));
                        copy_ranges.push((owner, a, b));
                    }
                }
            }
            join_ranges(written, ranges);
            join_copy_ranges(by_copy, copy_ranges);
            in_air_changed(written, by_copy);
            *settling = false;
            // What queues hold is looked at by the helper thread (it takes
            // locks a waiter may hold); the landed lists are reset by the
            // lander ([`lander`]), which this landing's notice wakes: not
            // here, where every settle waits for the landing to end.
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        // Only now, with no lock held and the waiters woken: the drops need
        // neither the line's lock nor the submission lock, and no waiter
        // counts on these objects being gone when it wakes (a settle is for
        // title memory, a fence, a value or the count of lists in the air,
        // all set above; the card's budget figures are read, not waited on).
        if last > 0 {
            bury(last);
        }
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` holds the last values signalled on the queues' fences
    /// (the fetch goes to the graphics queue). `seen` holds the pieces
    /// fetched already since the card was last waited for (several
    /// submissions settled together name the same ones).
    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut [u64; 2],
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        let _zone = larp_tracy::zone!("card copies back");
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        for (i, r) in plan.ranges.iter().enumerate() {
            for p in 0..r.span.pieces {
                if r.compared && differs[(r.at + p) as usize] == 0 {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched =
                    self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            work.fetched_used = coarse_ms();
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::listguard::reset(allocator)?;
                    crate::listguard::opened(list, allocator);
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                    }
                    close_list(&list)?;
                    crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                    self.card_sent(crate::queues::GRAPHICS);
                    let value = self.signal(submitted, crate::queues::GRAPHICS)?;
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)?;
                    let was_working = working(false);
                    wait_card(self.event, "a submission waited for at once");
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // The pieces' guards opened together, copy by copy, before
            // any is put back.
            for chunk in pieces.chunk_by(|a, b| a.0 == b.0) {
                plan.ranges[chunk[0].0].shadow.opening(chunk.iter().map(|&(_, lo, hi, _)| (lo, hi - lo)));
            }
            let mut title = Vec::new();
            for &(i, lo, hi, at) in &pieces {
                // SAFETY: the mapping of the fetched bytes, `total` of
                // them; the copy into it has run.
                let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                written[i] += merged;
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        let _ = self.submit(runs, false, false, crate::queues::GRAPHICS, [0; 2]);
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// other queue has run what is signalled on its fence up to `value` (a
    /// value signalled already): a wait on the queue, unless it was told
    /// to wait for that much before. Counted for `why` (a `WHY_` place of
    /// `crate::queues`) if a wait was put on the queue. Taken under the
    /// lock of [`Host::waited`], so that whatever any thread sends to the
    /// queue after it returns is behind the wait.
    fn order(&self, queue: usize, value: u64, why: usize) -> bool {
        let mut waited = self.waited.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a plain query.
        if value <= waited[queue] || completed_or_removed(&self.fences[crate::queues::other(queue)]) >= value {
            return false;
        }
        // SAFETY: our queue and the other queue's fence, at a value whose
        // signal is on that queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.fences[crate::queues::other(queue)], value) } {
            fail(format_args!("a host queue could not be told to wait for the other ({e})"));
        }
        crate::submitwork::add(crate::submitwork::WAITS, 1);
        waited[queue] = value;
        crate::queues::waited(queue, why);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_OTHER);
        // For the card's clock: the queue stands at this wait once what
        // was sent to it so far has run, until the other reaches `value`.
        if let Some(clock) = self.card_clock() {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.sent[queue];
            state.waits[queue].push_back((before, value));
            drop(state);
            clock.waits[queue].notify_one();
        }
        true
    }

    /// What host queue `queue`'s clock reads now, the clock its lists'
    /// timestamps are taken from, and its ticks a second.
    pub(crate) fn queue_clock(&self, queue: usize) -> Option<(u64, u64)> {
        let (mut card, mut ours) = (0, 0);
        // SAFETY: plain queries of our queue.
        unsafe {
            self.queues[queue].GetClockCalibration(&mut card, &mut ours).ok()?;
            Some((card, self.queues[queue].GetTimestampFrequency().ok()?))
        }
    }

    /// Signals host queue `queue`'s fence behind what was sent to it: the
    /// value (`submitted` is the submission lock's).
    fn signal(&self, submitted: &mut [u64; 2], queue: usize) -> windows::core::Result<u64> {
        submitted[queue] += 1;
        let value = submitted[queue];
        // SAFETY: our queue and its fence.
        unsafe { crate::listguard::signal(&self.queues[queue], &self.fences[queue], value) }?;
        crate::submitwork::add(crate::submitwork::SIGNALS, 1);
        self.signalled[queue].store(value, Ordering::Release);
        Ok(value)
    }

    /// Sends a submission's `lists` to host queue `queue` and signals its
    /// fence behind them: the value. Counted as sent beside the other
    /// queue's work where that queue has work the card may still run that
    /// this one was not told to wait for (diagnostics).
    fn send_lists(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        submission: u64,
    ) -> windows::core::Result<u64> {
        // (None where every list of the submission was left out: then only
        // the signal is sent.)
        if !lists.is_empty() {
            crate::cardzones::sending(self, queue, submission, lists.len());
            // SAFETY: closed lists and our queue.
            unsafe { crate::listguard::execute(&self.queues[queue], lists) };
            crate::submitwork::executed(queue, lists.len());
        }
        #[cfg(feature = "diagnostics")]
        {
            let other = crate::queues::other(queue);
            let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[queue];
            // SAFETY: a plain query.
            let done = completed_or_removed(&self.fences[other]);
            crate::queues::sent(queue, self.signalled[other].load(Ordering::Acquire) > waited.max(done));
        }
        #[cfg(not(feature = "diagnostics"))]
        crate::queues::sent(queue, false);
        self.signal(submitted, queue)
    }

    /// [`Host::send_lists`] in groups: `lists` up to each of `ends` (places
    /// in `lists`, rising, each below its length) go to the queue with the
    /// fence signalled behind them, then the rest as `send_lists` sends
    /// them. The fence values behind the groups that `ends` closes, in
    /// order, and the value behind the last. A group's signal is reached
    /// once the card has run everything sent to the queue up to it: the
    /// mark from which a bottom-of-pipe write at the end of its last list
    /// counts ([`late_met`]).
    fn send_groups(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        ends: &[usize],
        submission: u64,
    ) -> windows::core::Result<(Vec<u64>, u64)> {
        let mut marks = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends {
            crate::cardzones::sending(self, queue, submission, end - start);
            // (A group whose lists were all left out sends none; its signal stands.)
            if end > start {
                // SAFETY: closed lists and our queue.
                unsafe { crate::listguard::execute(&self.queues[queue], &lists[start..end]) };
                crate::submitwork::executed(queue, end - start);
            }
            marks.push(self.signal(submitted, queue)?);
            crate::queues::marked(queue);
            start = end;
        }
        let last = self.send_lists(submitted, queue, &lists[start..], submission)?;
        Ok((marks, last))
    }

    /// The flights of host queue `of` the card may still be running whose
    /// fence value is above `floor`, oldest first, each with what it
    /// touches (`None`: not known), given to `f` under the line's lock,
    /// with the value of `of`'s fence the other queue was told to wait for
    /// so far ([`Host::order`]). `None` if there are none.
    fn flights<R>(&self, of: usize, floor: u64, f: impl FnOnce(&[(u64, Option<&Touch>)], u64) -> R) -> Option<R> {
        let latest = self.signalled[of].load(Ordering::Acquire);
        let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[crate::queues::other(of)];
        // SAFETY: a plain query.
        let done = completed_or_removed(&self.fences[of]);
        let floor = floor.max(done);
        if latest <= floor {
            return None;
        }
        let line = line();
        let flights: Vec<(u64, Option<&Touch>)> = line
            .line
            .iter()
            .filter_map(|item| match item {
                Late::Run(flight) if flight.queue == of && flight.fence > floor => Some((flight.fence, flight.touch.as_deref())),
                _ => None,
            })
            .collect();
        if flights.is_empty() {
            return None;
        }
        Some(f(&flights, waited))
    }

    /// Before a send of the layer's to the graphics queue (title bytes,
    /// textures, tile mappings, copies on the card): behind every compute
    /// flight in the air, as what the title's shaders read through views
    /// picked from a heap is not tracked. Counted as a send if `touches`
    /// says a flight names what it writes, else as could not tell, by the
    /// send's `kind` (a `SEND_` place of `crate::queues`). The send is
    /// marked for the compute queue's lists ([`Host::sends_signal`]).
    fn graphics_send(&self, kind: usize, touches: impl Fn(&Touch) -> bool) {
        self.sends_made.store(true, Ordering::Relaxed);
        let decided = self.flights(crate::queues::COMPUTE, 0, |flights, waited| {
            let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
            let latest = live.last()?.0;
            Some((latest, live.iter().any(|(_, t)| t.is_none_or(&touches))))
        });
        if let Some(Some((latest, named))) = decided {
            let why = if named { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, latest, why) && !named {
                crate::queues::untold_send(kind);
            }
        }
    }

    /// After a submission's sends to the graphics queue (if it made any):
    /// the graphics queue's fence is signalled behind them, and the value is
    /// what every compute queue submission from here on goes behind
    /// ([`Host::compute_lists`]), whatever ran on the graphics queue after
    /// it.
    fn sends_signal(&self, submitted: &mut [u64; 2], late: bool) {
        if !self.sends_made.swap(false, Ordering::Relaxed) || !late {
            return;
        }
        match self.signal(submitted, crate::queues::GRAPHICS) {
            Ok(value) => self.sends_at.store(value, Ordering::Release),
            Err(e) => fail(format_args!("the sends to the graphics queue could not be followed by a signal ({e})")),
        }
    }

    /// Tile mappings of reserved buffers (`crate::sparse`) go to the
    /// graphics queue ahead of the submission's lists: `send` puts them on
    /// the queue it is given. With `unmaps` (mappings taken out) the queue
    /// goes behind every copy-queue write sent so far and every compute
    /// flight ([`Host::behind_copies`], [`Host::graphics_send`]): a list
    /// that holds nothing of the tiles may still read or write them there.
    /// New mappings need no wait: nothing sent before them reaches their
    /// tiles. Either way the send is marked, so that every compute submission
    /// from here on goes behind it ([`Host::sends_signal`]).
    pub(crate) fn tiles_send(&self, unmaps: bool, send: impl FnOnce(&ID3D12CommandQueue)) {
        if unmaps {
            self.behind_copies(crate::queues::GRAPHICS);
            self.graphics_send(crate::queues::SEND_TILES, |_| false);
        } else {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        crate::submitzones::host(|| send(&self.queues[crate::queues::GRAPHICS]));
    }

    /// The graphics queue goes behind every copy sent to the copy queue so far, before tile
    /// mappings of the pieces' buffers, which the copy queue writes (`crate::sparse::send`,
    /// under the submission lock).
    pub(crate) fn tiles_behind_copies(&self) {
        self.behind_copies(crate::queues::GRAPHICS);
    }

    /// A send mapped chunks of the pieces' buffers on the graphics queue
    /// (`crate::sparse::send`, under the submission lock): a fence of
    /// their own is signalled behind them there, for the copy queue
    /// ([`Host::copies_behind_tiles`]). The queues' own fences are left to
    /// the submissions.
    pub(crate) fn geometry_tiles_sent(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed) + 1;
        // SAFETY: our queue and a fence of ours.
        if let Err(e) = unsafe { crate::listguard::signal(&self.queues[crate::queues::GRAPHICS], &self.tiles_fence, value) } {
            fail(format_args!("the tile mappings' fence could not be signalled on the graphics queue ({e})"));
        }
        crate::submitwork::add(crate::submitwork::SIGNALS, 1);
        self.tiles_sent.store(value, Ordering::Relaxed);
    }

    /// The copy queue runs nothing sent to it from here on before the
    /// graphics queue has mapped every chunk of the pieces' buffers whose
    /// mapping was sent to it so far: a wait on the copy queue for the mappings' fence,
    /// unless it waits for that much already or the fence has reached it.
    /// Under the submission lock, as the sends are. No queue waits for
    /// what is sent after its own wait: the fence's signal is on the
    /// graphics queue before this wait is on the copy queue, and a host
    /// queue's wait for the copy queue ([`Host::behind_copies`]) is for a
    /// signal the copy queue got before or gets behind this.
    fn copies_behind_tiles(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed);
        if value <= self.tiles_waited.load(Ordering::Relaxed) {
            return;
        }
        self.tiles_waited.store(value, Ordering::Relaxed);
        // SAFETY: a plain query.
        if completed_or_removed(&self.tiles_fence) >= value {
            return;
        }
        // SAFETY: our queue and a fence of ours, at a value whose signal is
        // on the graphics queue.
        if let Err(e) = unsafe { self.copy_queue.Wait(&self.tiles_fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        crate::submitwork::add(crate::submitwork::WAITS, 1);
        crate::pieces::copies_waited();
    }

    /// The title's waits put a submission to host queue `queue` behind the
    /// flights `after` names (per host queue, [`Host::execute_late`]): the
    /// other queue's fence value its work is behind by the title's waits,
    /// this one's or an earlier one's on the same queue. What is above it
    /// on the other queue the title left unordered against this submission.
    fn title_ordered(&self, queue: usize, after: [u64; 2]) -> u64 {
        let other = after[crate::queues::other(queue)];
        self.ordered[queue].fetch_max(other, Ordering::AcqRel).max(other)
    }

    /// Before a graphics queue submission's lists (what they touch `g`) go
    /// to the card: behind each compute flight in the air they share
    /// something with ([`meet`]), behind every compute flight if the
    /// layer takes a texture a flight may read through a view picked from
    /// a heap to a copy layout ([`untold`]), and behind a compute flight
    /// whose copy back takes a texture to a copy layout that the lists may
    /// reach so ([`bracketed`]). `floor` is the compute queue's fence value
    /// the title's waits put them behind ([`Host::title_ordered`]).
    fn graphics_lists(&self, g: &Touch, floor: u64) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let Some((shared, untold)) =
            self.flights(COMPUTE, floor, |flights, waited| across(GRAPHICS, g, flights, waited, floor))
        else {
            return;
        };
        self.order(GRAPHICS, shared, crate::queues::WHY_SHARED);
        if let Some((latest, found)) = untold {
            let waited = self.order(GRAPHICS, latest, crate::queues::WHY_UNTOLD);
            crate::queues::untold_textures(GRAPHICS, found, waited);
        }
    }

    /// Before a compute queue submission's lists (what they touch `c`) go
    /// to the card: behind what they need of the graphics queue, and no
    /// more. One wait, for the furthest of
    /// - `title`, the graphics queue's fence value behind the list that
    ///   ends at the bottom-of-pipe write that met the title's value waits
    ///   before them (the flight's own if the write did not end its list);
    /// - with `setup` (a title list with a wait for earlier work), all sent
    ///   to the graphics queue so far;
    /// - the layer's last sends ([`Host::sends_signal`]): its own, or an
    ///   earlier submission's;
    /// - each graphics flight in the air they share something with
    ///   ([`meet`]), every one if the layer takes a texture a flight may
    ///   read through a view picked from a heap to a copy layout
    ///   ([`untold`]), and one whose copy back takes a texture to a copy
    ///   layout that the lists may reach so ([`bracketed`]);
    ///
    /// counted for the reason that asked the furthest (the title's first on
    /// a tie, then a setup list's, the sends', what both touch). `floor` is
    /// the graphics queue's fence value the title's waits put them behind
    /// ([`Host::title_ordered`]).
    fn compute_lists(&self, c: &Touch, title: u64, floor: u64, setup: bool) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let mut need = (title, crate::queues::WHY_TITLE);
        let mut raise = |value: u64, why: usize| {
            if value > need.0 {
                need = (value, why);
            }
        };
        if setup {
            raise(self.signalled[GRAPHICS].load(Ordering::Acquire), crate::queues::WHY_SETUP);
        }
        raise(self.sends_at.load(Ordering::Acquire), crate::queues::WHY_SEND);
        let mut found = [0; 2];
        if let Some((shared, untold)) = self.flights(GRAPHICS, floor, |flights, waited| across(COMPUTE, c, flights, waited, floor)) {
            raise(shared, crate::queues::WHY_SHARED);
            if let Some((latest, textures)) = untold {
                raise(latest, crate::queues::WHY_UNTOLD);
                found = textures;
            }
        }
        let (value, why) = need;
        let waited = self.order(COMPUTE, value, why) && why == crate::queues::WHY_UNTOLD;
        if found != [0; 2] {
            crate::queues::untold_textures(COMPUTE, found, waited);
        }
    }

    /// A compute queue submission's lists go behind the relay's last fetch
    /// of card copies' pieces on the graphics queue ([`RELAY_FETCH`]), if
    /// the card has not run it: a wait on the relay's own fence. Called
    /// with [`QUEUE_ORDER`] held up to the lists' `ExecuteCommandLists`, so
    /// that a fetch is either behind them (it waits for every compute flight
    /// sent before it) or ahead of them. (Not in the card's clock's waits:
    /// the compute queue counts as running while it stands there.)
    fn behind_fetch(&self) {
        let mark = {
            let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
            match mark.as_mut() {
                Some(m) if m.told < m.value => {
                    m.told = m.value;
                    Some((m.fence.clone(), m.value))
                }
                _ => None,
            }
        };
        let Some((fence, value)) = mark else { return };
        // SAFETY: a plain query.
        if completed_or_removed(&fence) >= value {
            return;
        }
        // SAFETY: our queue and the relay's fence, at a value whose signal
        // is on the graphics queue.
        if let Err(e) = unsafe { self.queues[crate::queues::COMPUTE].Wait(&fence, value) } {
            fail(format_args!("the compute queue could not be told to wait for the relay's fetch ({e})"));
        }
        crate::submitwork::add(crate::submitwork::WAITS, 1);
        crate::queues::waited(crate::queues::COMPUTE, crate::queues::WHY_FETCH);
        crate::cardzones::behind(crate::queues::COMPUTE, crate::cardzones::WAIT_FETCH);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` on host queue `queue`
    /// (`crate::queues`), behind the flights whose fence values `after`
    /// names per host queue (the title's value waits before them met by
    /// those flights' bottom-of-pipe writes), and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, queue: usize, after: [u64; 2]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        // The profiler's zones of what is done here around the submission.
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Join);
        late_threads();
        // Backpressure before preparing, with no lock held: at the
        // limit of lists in the air this thread waits for landings
        // here instead of after joining, where the wait used to hold
        // the submission lock and stall every other queue's first
        // send behind it. The landing thread needs no lock of ours,
        // and this submission has sent nothing yet, so nothing it
        // waits for can be waiting for it.
        if line().lists >= LATE_MOST {
            let gate = crate::critpath::now();
            relay_wait(WHY_MOST, |line| line.lists < LATE_MOST);
            crate::critpath::since(crate::critpath::MOST_GATE, gate);
        }
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit(&runs, true, false, queue, after)
        };
        let Some((submitted, sent)) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return;
        };
        let joining = crate::critpath::now();
        let most = {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += order.len();
            items.push(Late::Run(Flight {
                number: sent.number,
                queue: sent.queue,
                fence: sent.fence,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
            *flying >= LATE_MOST
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        crate::critpath::since(crate::critpath::JOIN, joining);
        crate::submitzones::to(crate::submitzones::Place::Most);
        // The submission is sent and joined: the lock's work is done.
        // Let it go before any backpressure wait, so another queue's
        // submission can prepare and send while this thread waits for
        // landings. Order is kept: this submission reached its queue
        // and the line before the lock was let go, and the next one
        // can only send after taking it. The count in the air can
        // pass the limit by the submissions other threads had already
        // gated and prepared meanwhile (one a title queue, in
        // practice); the gate above is what bounds it now.
        drop(submitted);
        if most {
            // Until there are fewer, not until there are none.
            let waiting = crate::critpath::now();
            relay_wait(WHY_MOST, |line| line.lists < LATE_MOST);
            crate::critpath::since(crate::critpath::MOST_WAIT, waiting);
        } else {
            LINE_MOVED.notify_one();
        }
        // (The lists of landed flights are reset by the lander, which each
        // landing wakes: not here, on the thread the frame waits for, nor
        // on the relay, whose landings every settle waits for.)
    }

    /// Runs `list`, a closed list of frame generation's
    /// (`crate::dlssfg`), on the graphics queue, behind everything sent to
    /// it so far, and signals `fence` with `value` behind it. The list
    /// reads the texture the title presents and textures of the caller's
    /// own, and writes those and the swap chain's buffer: nothing a flight
    /// lands, so it is no flight and nothing settles for it.
    pub(crate) fn run_own(&self, list: &ID3D12GraphicsCommandList, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: a closed list, our queue and the caller's fence.
        unsafe {
            crate::listguard::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
            crate::listguard::signal(&self.queues[crate::queues::GRAPHICS], fence, value)?;
        }
        self.card_sent(crate::queues::GRAPHICS);
        Ok(())
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], true, true, crate::queues::GRAPHICS, [0; 2]) else {
            return 0;
        };
        let number = sent.number;
        {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += 1;
            items.push(Late::Run(Flight {
                number,
                queue: sent.queue,
                fence: sent.fence,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    /// Waits until the thread that lands flights ([`relay_worker`]) has
    /// landed everything in the air ([`late`]) and nothing is being landed.
    /// Every point that settled the flights comes here, so each still sees
    /// title memory, fences and bottom-of-pipe values as after a settle.
    /// `submitted` is the submission lock's value (held by the caller; the
    /// landing thread never takes it); `why` one of the `WHY_` places.
    /// Nothing happens if nothing flies.
    fn settle(&self, _submitted: &mut [u64; 2], why: usize) {
        if !late() {
            return;
        }
        let _zone = larp_tracy::zone!("settle: every flight landed", "why {why}");
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
        relay_wait(why, |line| line.line.is_empty() && !line.settling);
    }

    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent to host
    /// queue `queue` (the graphics queue without `late`), behind the flights
    /// `after` names, and what is to be done once they have run comes back
    /// with the submission lock still held.
    /// Runs [`sweep`] before a submission, outside the submission lock
    /// (`self.submitted`): at once when no flights are in the air, else after
    /// [`SWEEP_SETTLE_MS`] (`stage::sweep` and `shadow::let_go_idle` guard
    /// in-flight resources by idle frames, references and deferred
    /// retirement). One thread sweeps at a time; another submission meanwhile
    /// goes on without it. From larpcity e33e3692 (#3986), where the sweep
    /// ran under the lock and every other thread's submission waited.
    fn sweep_before_submit(&self, late: bool) {
        tick();
        let behind = late && flying();
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let due = !behind || now_ms() > SWEPT.load(Ordering::Relaxed) + SWEEP_SETTLE_MS;
        if due && let Some(_guard) = try_enter_sweep(&SWEEPING) {
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
    }

    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        after: [u64; 2],
    ) -> Option<(std::sync::MutexGuard<'a, [u64; 2]>, Sent)> {
        // The critical-path stage boundary (`crate::critpath`), moved
        // on at each stage below; `None` with the times off.
        let mut crit = crate::critpath::now();
        let queue = if late { queue } else { crate::queues::GRAPHICS };
        let mut delivery = crate::submitgap::Trace::begin(runs, own, late);
        // Diagnostics, with the fed heap's check: the lists' host queue,
        // for its lines (`crate::heapfeed::Reads::check`).
        #[cfg(feature = "diagnostics")]
        let _fed = crate::heapfeed::Submitting::to(queue);
        // The profiler's zones of the stages from here to the return.
        let _zones = crate::submitzones::submission();
        #[cfg(feature = "diagnostics")]
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        // Diagnostics: the phases of the submission (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Begin);
        // The sweep, before the submission lock (larpcity e33e3692, #3986):
        // other threads' submissions no longer wait behind it.
        crate::submitzones::to(crate::submitzones::Place::Sweep);
        self.sweep_before_submit(late);
        crit = crate::critpath::since(crate::critpath::SWEEP, crit);
        crate::submitzones::to(crate::submitzones::Place::Lock);
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        crit = crate::critpath::since(crate::critpath::LOCK, crit);
        delivery.locked();
        crate::submitwork::add(crate::submitwork::SUBMISSIONS, 1);
        #[cfg(feature = "diagnostics")]
        let locked = std::time::Instant::now();
        crate::submitzones::to(crate::submitzones::Place::Plan);
        let was_working = working(true);
        submitting(1, runs.len());
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        if late {
            plan_card_order(runs);
        } else {
            PLANNED.with(|p| p.borrow_mut().clear());
        }
        crate::submitzones::to(crate::submitzones::Place::Blocked);
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if let Some(why) = late_blocked(runs) {
            if why == WHY_READ {
                #[cfg(feature = "diagnostics")]
                let read_settle = ReadSettle::begin(runs);
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                relay_wait(why, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                #[cfg(feature = "diagnostics")]
                read_settle.end();
            } else {
                self.settle(&mut submitted, why);
            }
        }
        crit = crate::critpath::since(crate::critpath::PLAN_BLOCKED, crit);
        crate::submitzones::to(crate::submitzones::Place::Begin);
        let behind = late && flying();
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        // The title's freed view slots whose lists have finished go back to its pool.
        crate::slotfree::send();
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        crate::timeline::links::record(|| crate::timeline::links::Row {
            event: "submit", host: this_submission, queue: queue as u32,
            data: [runs.len() as u64, u64::from(late), u64::from(own), 0], ..Default::default()
        });
        // The graphics queue's work of this submission (its sends, and its
        // lists if they run there) goes behind a compute flight the title's
        // value waits before it wait for. Otherwise it waits for compute
        // flights only where a send or the lists touch what they touch
        // ([`Host::graphics_send`], [`Host::graphics_lists`]). Compute
        // lists go behind the graphics queue's work they need, and no more
        // ([`Host::compute_lists`]).
        if queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, after[crate::queues::COMPUTE], crate::queues::WHY_TITLE);
        }
        let floor = self.title_ordered(queue, after);
        crate::queues::submitted(queue);
        // A title list with a wait for earlier work (its setup lists): the
        // submission goes behind everything submitted before it on both
        // host queues (on the compute queue at [`Host::compute_lists`]); on
        // its own queue the wait is the list's, recorded anew where the
        // list was submitted before with no reset ([`Host::sync_list`]).
        let mut setup = false;
        for r in runs {
            let repeat = r.repeat();
            setup |= repeat.syncs;
            if repeat.again {
                crate::queues::repeated(queue, repeat.syncs, repeat.worked);
            }
        }
        if setup && queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, submitted[crate::queues::COMPUTE], crate::queues::WHY_SETUP);
        }
        // Uploads into title texture objects at the title's events
        // (`crate::texevents`, the video planes): on the queue ahead of
        // every list of this submission.
        self.object_send();
        // The ranges shaders write are counted for it (with the relay).
        crate::shadow::preparing(this_submission);
        crit = crate::critpath::since(crate::critpath::BEGIN, crit);
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let (lock, before) = ((locked - called).as_micros() as u64, (started - locked).as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        // Reuse the submitting thread's `Batch` capacity across submissions.
        thread_local! {
            static BATCH_POOL: std::cell::RefCell<Batch> = std::cell::RefCell::new(Batch::default());
        }
        let mut batch = BATCH_POOL.with(|b| std::mem::take(&mut *b.borrow_mut()));
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (one run showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        crate::submitzones::to(crate::submitzones::Place::AskOnce);
        crate::vmcalls::set(crate::vmcalls::Phase::AskOnce);
        // One write-watch asking for everything the submission refreshes
        // (`crate::watch::ask_once`): per copy, the span of its refreshed
        // ranges.
        {
            thread_local! {
                static ASK_SCRATCH: std::cell::RefCell<(FastMap<usize, (usize, usize)>, Vec<(usize, usize)>)> =
                    std::cell::RefCell::new((FastMap::default(), Vec::new()));
            }
            ASK_SCRATCH.with(|cell| {
                let (spans, ranges) = &mut *cell.borrow_mut();
                spans.reuse();
                ranges.reuse();
                for list in runs {
                    for step in &list.deferred().copies {
                        if let Step::Refresh(shadow, address, len, _) = step
                            && !shadow.unwatched()
                        {
                            let span = spans
                                .entry(std::sync::Arc::as_ptr(shadow) as usize)
                                .or_insert((*address, *address + *len));
                            *span = (span.0.min(*address), span.1.max(*address + *len));
                        }
                    }
                }
                // The sources of steps done on the card ([`copy_late`],
                // [`refresh_late`]): whether the title wrote them under the
                // flights' writes is told by this asking.
                let mut add_span = |shadow: &std::sync::Arc<crate::shadow::Shadow>, a: usize, b: usize| {
                    if shadow.unwatched() {
                        return;
                    }
                    let span = spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert((a, b));
                    *span = (span.0.min(a), span.1.max(b));
                };
                PLANNED.with(|p| {
                    for planned in p.borrow().values() {
                        match planned {
                            Planned::Copy(source, _, src, len, _) => add_span(source, *src, *src + *len),
                            Planned::Refresh(pieces) => {
                                for (w, a, b) in pieces {
                                    add_span(w, *a, *b);
                                }
                            }
                            Planned::Fill(shadow, _, _, _, _, from, to) => add_span(shadow, *from, *to),
                            Planned::Wait(..) => {}
                        }
                    }
                });
                ranges.extend(spans.values().copied());
                crate::watch::ask_once(ranges);
                // Steps planned for the card whose source the title wrote under
                // the flights' writes: off the plan, and if that blocks the
                // submission now, the wait it would have had before its steps
                // (only for the flights that write what it reads), and the
                // asking again (the landing wrote title memory).
                if late && recheck_plan() && late_blocked(runs) == Some(WHY_READ) {
                    let settling = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                    }
                    let waited = settling.elapsed();
                    CARD_ORDER[7].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                    crate::watch::ask_once(ranges);
                }
                // Behind flights: the title wrote memory that a flight's shaders
                // may write too, and this submission refreshes it. The flights
                // are settled, and the asking made again: the copy-back wrote
                // title memory, which other copies of it must see.
                if behind && stale_under_flights(runs) {
                    let settling = std::time::Instant::now();
                    self.settle(&mut submitted, WHY_STALE);
                    settled += settling.elapsed();
                    crate::watch::ask_once(ranges);
                }
            });
        }
        crit = crate::critpath::since(crate::critpath::ASK, crit);
        crate::vmcalls::set(crate::vmcalls::Phase::Refresh);
        let mut noted = PreludeNotes::default();
        // Where groups of `lists` end ([`Host::send_groups`]), and per run
        // the group its list is in.
        let mut ends: Vec<usize> = Vec::new();
        let mut groups_of: Vec<usize> = Vec::with_capacity(runs.len());
        // The planned fills' waits, gathered by list in one pass over
        // the plan: gathering each list's by rescanning the whole plan
        // was quadratic in lists x planned steps, on the serial path
        // before the first send. Each list's waits keep the order the
        // rescan found them in.
        let mut waits_of: Vec<Vec<(usize, usize)>> = vec![Vec::new(); runs.len()];
        PLANNED.with(|p| {
            for v in p.borrow().values() {
                if let &Planned::Wait(l, a, b) = v
                    && let Some(waits) = waits_of.get_mut(l)
                {
                    waits.push((a, b));
                }
            }
        });
        for (i, list) in runs.iter().enumerate() {
            crate::submitzones::to(crate::submitzones::Place::Steps);
            // Fills of this list to be done on the CPU once the flights
            // that write their bytes have landed ([`fill_late`]): waited
            // for here, with no list's steps under way.
            {
                let waits = &waits_of[i];
                if !waits.is_empty() {
                    let met = |line: &Line| waits.iter().any(|&(a, b)| touches(&line.written, a, b));
                    if met(&line()) {
                        let waiting = std::time::Instant::now();
                        {
                            let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                            relay_wait(WHY_READ, |line| !met(line));
                        }
                        let waited = waiting.elapsed();
                        FILL_LATE[1].fetch_add(1, Ordering::Relaxed);
                        FILL_LATE[2].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                        settled += waited;
                    }
                }
            }
            let had_deferred = list.run_deferred(&mut batch);
            crate::submitzones::to(crate::submitzones::Place::Preludes);
            firsts.push(lists.len());
            let repeat = list.repeat();
            if repeat.again
                && repeat.syncs
                && let Some(sync) = self.sync_list(this_submission)
            {
                lists.push(Some(sync));
            }
            if let Some(prelude) = list.prelude(&mut noted) {
                lists.push(Some(prelude));
            }
            crate::cardzones::layers_before(i, queue);
            let position = lists.len();
            // A list given back with nothing recorded since (that of a
            // title list submitted again with no reset) is not run: its
            // allocator may have been reset since.
            if list.released() && !list.unopened() {
                crate::allocators::skipped();
            } else if crate::perf_flags::opt_skip_untouched_lists()
                && !crate::pix::capturing()
                && !own
                && list.is_title()
                && !had_deferred
                && list.skippable_after_steps()
            {
                // Only skip empty title-owned command lists (never internal layer
                // lists such as present(), rt, capture, or passrec, which record
                // directly onto the host list without touching `deferred`). Kept
                // in `runs` for normal allocator reset.
                #[cfg(feature = "diagnostics")]
                crate::allocators::skipped_untouched();
                crate::cardzones::discard(list);
                crate::hudless::submitted(list.take_hudless());
            } else {
                // Copies into depth textures earlier lists left for
                // later that this one is the first to need
                // (`LARP_TWIN_LATE`), from the layouts those lists left.
                if let Some(late) = list.late_before(queue) {
                    lists.push(Some(late));
                }
                // Its title barriers run, in this order: the layouts they
                // leave are the textures' from here.
                list.layouts_submitted();
                // (A list no host command opened holds none: `LARP_LIST_OPEN_LATE`.)
                // Nor is one sent that was opened and took no command: the title's steps
                // for it were done above. (An RX 5700 XT can be removed at such a list.)
                if !list.unopened() && !(list.is_title() && list.unused.load(Ordering::Relaxed)) {
                    label(list.object(), || {
                        let whose = if list.is_title() { "title list" } else { "own list" };
                        format!("{whose} {i} of submission {this_submission}")
                    });
                    lists.push(list.object().cast().ok());
                }
                list.late_after(queue);
                // Frame generation's colour without the interface: a copy this list recorded
                // before the title's interface composite is the frame's (`crate::hudless`).
                crate::hudless::submitted(list.take_hudless());
            }
            crate::timeline::links::record(|| crate::timeline::links::Row {
                event: if lists.len() > position { "run" } else { "skip" },
                host: this_submission, list: list.id(), queue: queue as u32,
                data: [i as u64, position as u64, u64::from(list.is_title()), 0], ..Default::default()
            });
            // A list that ends at a bottom-of-pipe value write a queue may
            // wait for ends a group: the fence is signalled behind it, and
            // the write counts from there, not from the end of the flight.
            groups_of.push(ends.len());
            if late && list.ends_at_write() {
                ends.push(lists.len());
            }
        }
        // Copies of the textures the title reads by raw address
        // (`crate::copyback`), behind the lists that wrote them; every
        // host texture's layouts are as the lists leave them.
        if !own {
            if let Some(behind) = crate::copyback::behind(self, runs, this_submission, &mut noted.moves) {
                lists.push(Some(behind));
            }
        }
        crit = crate::critpath::since(crate::critpath::STEPS, crit);
        crate::submitzones::to(crate::submitzones::Place::Flush);
        batch.flush();
        batch.refreshes.reuse();
        batch.index.reuse();
        BATCH_POOL.with(|b| *b.borrow_mut() = batch);
        crate::submitzones::to(crate::submitzones::Place::Snapshots);
        crate::watch::ask_once_end();
        crate::vmcalls::set(crate::vmcalls::Phase::Snapshot);
        // The snapshots of the ranges shaders may write, left for now
        // (`crate::shadow::take_snapshots`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        crate::vmcalls::set(crate::vmcalls::Phase::CardBefore);
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late;
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        crit = crate::critpath::since(crate::critpath::FLUSH_SNAP, crit);
        // The pieces' uploads (`crate::pieces`): ahead of everything of
        // this submission (merged into `small_and_heap_send` when copy batching is ON).
        if !crate::perf_flags::opt_copy_batch() {
            crate::submitzones::to(crate::submitzones::Place::PiecesSend);
            self.pieces_send(this_submission);
        }
        // Textures of the title's events (`crate::texevents`): their copies
        // ahead of this submission's lists, then the slots the events wrote.
        crate::submitzones::to(crate::submitzones::Place::TextureSend);
        delivery.textures();
        self.texture_send(this_submission);
        // Buffer objects (`crate::bufobj`, diagnostics): the lists that used
        // one while a write lock on it was open, against the lock now; and
        // the check's sweep, once a frame.
        // An object a list used under an open write lock: the title wrote
        // the bytes the list reads before it recorded the use, and the
        // close that would send them up has not come or comes later. Its
        // bytes as they are now go up ahead of this submission, as the
        // console's GPU reads them when the list runs.
        // Each object goes up once a submission however many of its lists used it: every
        // upload lands ahead of all of them and reads the same title memory.
        let mut sent_objects: Option<FastSet<usize>> = None;
        for l in runs.iter() {
            // Diagnostics: the list's uses of textures against the title's
            // barriers, in the order of submission.
            #[cfg(feature = "diagnostics")]
            crate::barriers::submitted(l);
            let used = l.take_open_uses();
            for object in used.iter().filter(|o| o.in_class()) {
                if !sent_objects.get_or_insert_default().insert(std::sync::Arc::as_ptr(object) as usize) {
                    continue;
                }
                crate::bufobj::lock_event(object);
                if matches!(crate::shadow::object_written(object), crate::bufobj::Closed::Sent) {
                    crate::bufobj::sent_at_submission(object.len as u64);
                }
            }
            #[cfg(feature = "diagnostics")]
            if !used.is_empty() {
                crate::bufobj::submitting(used);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::bufobj::check::sweep();
        delivery.tail();
        // Taken buffers' and buffer objects' bytes
        // (`crate::shadow::owned_sends`): up ahead of everything.
        crate::submitzones::to(crate::submitzones::Place::SmallSend);
        if crate::perf_flags::opt_copy_batch() {
            self.small_and_heap_send(this_submission);
        } else {
            if crate::shadow::owned_sends_waiting() {
                self.small_send(this_submission);
            }
            // The fed heap's copies (`crate::heapfeed`), whichever threads
            // queued them: to the copy queue, and this submission's lists behind
            // them where they are sent ([`Host::behind_copies`]).
            if crate::heapfeed::queued() {
                crate::heapfeed::send(self, this_submission);
            }
        }
        // The sends ahead recorded into one list ([`Host::ahead_list`]): to
        // the graphics queue now, ahead of the tile mappings and the lists.
        self.ahead_send(this_submission);
        // Tile mappings of reserved buffers (`crate::sparse`): the memory of
        // what the lists of this submission and later ones use, on the
        // graphics queue ahead of them.
        crate::sparse::send(self);
        crate::submitzones::to(crate::submitzones::Place::CardBefore);
        let card = self.card_before(runs, flown);
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        self.sends_signal(&mut submitted, late);
        crit = crate::critpath::since(crate::critpath::SENDS_AHEAD, crit);
        let prepared = std::time::Instant::now();
        // What the lists touch, kept with the flight for the other queue's
        // work while they may run; the lists behind the other queue's
        // flights they need. (Every signal of a host queue is made under the
        // submission lock: the next on `queue` is this submission's first.)
        let touch = late.then(|| Box::new(Touch::of(runs, card.as_ref(), &noted, submitted[queue])));
        if let Some(t) = &touch {
            if queue == crate::queues::GRAPHICS {
                self.graphics_lists(t, floor);
            } else {
                self.compute_lists(t, after[crate::queues::GRAPHICS], floor, setup);
            }
        }
        crit = crate::critpath::since(crate::critpath::TOUCH_ORDER, crit);
        if late {
            crate::submitzones::to(crate::submitzones::Place::Execute);
            let signalled = crate::submitzones::host(|| {
                // The compute queue's lists and the relay's fetch go to the
                // queues one at a time ([`Host::behind_fetch`]).
                let _order = (queue == crate::queues::COMPUTE).then(|| {
                    let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    self.behind_fetch();
                    order
                });
                // A group that would end with the submission's last list
                // is the submission itself.
                ends.retain(|&end| end < lists.len());
                // Behind every copy the copy queue was sent so far, whichever
                // thread queued it: the lists may read what any of them
                // copies.
                self.behind_copies(queue);
                self.send_groups(&mut submitted, queue, &lists, &ends, this_submission)
            });
            self.card_sent(queue);
            crate::submitzones::to(crate::submitzones::Place::After);
            let (marks, fence) = match signalled {
                Ok(sent) => sent,
                Err(e) => fail(format_args!("a submission sent ahead could not be followed by a signal ({e})")),
            };
            crit = crate::critpath::since(crate::critpath::SEND, crit);
            let back = declared_writes(runs);
            let closed = closed_ranges(runs);
            let mut backs = Vec::new();
            let mut writes = Vec::new();
            for (index, list) in runs.iter().enumerate() {
                let deferred = list.deferred();
                for &(_, at, [row, rows, pitch]) in &deferred.backs {
                    if row != 0 && rows != 0 {
                        let span = (rows - 1).saturating_mul(pitch).saturating_add(row);
                        backs.push((at, at.saturating_add(span)));
                    }
                }
                if let Some(&group) = groups_of.get(index) {
                    let mark = marks.get(group).copied().unwrap_or(fence);
                    writes.extend(deferred.writes.iter().map(|&(at, what, bytes)| (at, what, bytes, mark)));
                }
            }
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            crate::stutter::add(crate::stutter::Work::Submissions, (prepared - started).saturating_sub(settled).as_micros() as u64);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock, before);
            let sent = Sent {
                number: this_submission,
                queue,
                fence,
                card,
                back,
                closed,
                backs,
                writes,
                touch,
                layers: crate::cardzones::layers_sent(runs.len(), queue, delivery),
                sent_at: crate::cardzones::sent_at(delivery),
            };
            working(was_working);
            crate::critpath::since(crate::critpath::AFTER_LATE, crit);
            return Some((submitted, sent));
        }
        // Diagnostics: each list on its own, timed (`LARP_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        crate::submitzones::to(crate::submitzones::Place::Sync);
        submitting(2, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Card);
        // Behind every copy the copy queue was sent so far, as above.
        self.behind_copies(crate::queues::GRAPHICS);
        for (i, group) in groups.iter().enumerate() {
            let _zone = larp_tracy::zone!("synchronous submission: run and wait");
            let started = std::time::Instant::now();
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                let waited = self.send_lists(&mut submitted, crate::queues::GRAPHICS, group, this_submission).and_then(|value| {
                    self.card_sent(crate::queues::GRAPHICS);
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)
                });
                match waited {
                    Ok(()) => {
                        if i == 0 {
                            crit = crate::critpath::since(crate::critpath::SEND, crit);
                        }
                        working(false);
                        let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                        // A submission the card has not finished past the
                        // grace is named with what it holds (diagnostics),
                        // then waited for under the bounded essential wait
                        // ([`wait_card_saying`]) in every build: before,
                        // only a diagnostics build said anything or looked
                        // for a removed device, and the rest waited
                        // `INFINITE` for a fence a removed device may
                        // never signal.
                        let saying = || {
                            #[cfg(feature = "diagnostics")]
                            {
                                let held = if timing() { &runs[i..=i] } else { &runs[..] };
                                tracing::warn!(lists = held.len(), submission = this_submission, "host submission: not finished yet; its lists follow");
                                for (n, run) in held.iter().enumerate() {
                                    let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
                                    let notes = run.notes.lock().unwrap_or_else(|e| e.into_inner());
                                    tracing::warn!("  unfinished list {n}: {} commands, pipelines {pipelines:?}", notes.len());
                                    // (all of them: the one the card stopped in may be the
                                    // list's first, as vkd3d-proton's breadcrumbs showed)
                                    for note in notes.iter().take(400) {
                                        tracing::warn!("  unfinished list {n} command: {}", note.0.chars().take(6000).collect::<String>());
                                    }
                                }
                            }
                        };
                        wait_card_saying(self.event, "a host submission", &saying);
                        stood(started);
                        working(true);
                    }
                    // Not sent, or sent and not waited for: what follows
                    // counts this submission finished, and what it retired
                    // is freed on that count, under lists that may run.
                    Err(e) => fail(format_args!("a synchronous submission could not be sent and waited for ({e})")),
                }
            }
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let mut timed = 0.0;
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    timed += ms;
                    crate::copystat::command_took(&op, ms);
                }
                // What the wait took past the timed commands.
                use crate::copystat::C;
                let outside = (started.elapsed().as_secs_f64() * 1e3 - timed).max(0.0);
                crate::copystat::add(C::TimedGroups, 1);
                crate::copystat::add(if i == 0 { C::TimedOutsideFirstUs } else { C::TimedOutsideUs }, (outside * 1e3) as u64);
                let notes = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                crate::copystat::add(C::UntimedCommands, notes.saturating_sub(STAMPS as usize - 1) as u64);
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::debug!(ms = started.elapsed().as_millis(), commands, "host lists: a slow one (timing run)");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::debug!("  slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        let _ = &firsts;
        crate::cardzones::layers_unread();
        FINISHED.store(this_submission, Ordering::Release);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        crate::stutter::add(crate::stutter::Work::Submissions, (prepared - started).as_micros() as u64);
        crate::stutter::add(crate::stutter::Work::Card, gpu.as_micros() as u64);
        crate::cardmem::waited_on_card(gpu.as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            tracing::warn!(ms = gpu.as_millis(), lists = runs.len(), ?pipelines, "host submission: slow, over 250 ms");
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            // Flights sent ahead were settled before this submission was
            // sent: the card stood in one of these lists.
            for (n, run) in runs.iter().enumerate() {
                let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
                tracing::error!("the submission at the removal, list {n} of {}: pipelines {pipelines:?}", runs.len());
            }
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs) + &crate::listguard::recent(),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Back);
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = declared_writes(runs);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock, before);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if crate::host::late() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        crate::critpath::since(crate::critpath::AFTER_SYNC, crit);
        // What waited for this submission goes once the submission lock is
        // let go (the drops need no lock of ours, and no other submission
        // need wait for them), and still before the caller hears that the
        // submission is done.
        drop(submitted);
        bury(this_submission);
        working(was_working);
        None
    }

    /// The faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (the whole
    /// command in a diagnostics build, the program in one without; or, in
    /// lists that never started, the pipelines they bind).
    fn removal_data(&self, runs: &[&HostList]) -> String {
        if !dred_capture_on() {
            return String::new();
        }
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            // vkd3d-proton has only the settings, as stubs: no data.
            return "; no device-removed data from this D3D12".to_owned();
        };
        let mut text = String::new();
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Around the place each queue stopped at: its last lists done and
            // its first not done, by name, with their commands.
            let mut queues: Vec<(usize, Vec<(bool, String)>)> = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                node = p.pNext;
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let name = if p.pCommandListDebugNameW.is_null() {
                    "unnamed".to_owned()
                } else {
                    p.pCommandListDebugNameW.to_string().unwrap_or_default()
                };
                let history = if p.pCommandHistory.is_null() {
                    &[]
                } else {
                    std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize)
                };
                let said = format!("{done}/{} {name} [{}]", p.BreadcrumbCount, commands_said(history));
                let queue = p.pCommandQueue.as_ref().map_or(0, |q| q.as_raw() as usize);
                let entry = (done >= p.BreadcrumbCount, said);
                match queues.iter_mut().find(|(q, _)| *q == queue) {
                    Some((_, lists)) => lists.push(entry),
                    None => queues.push((queue, vec![entry])),
                }
            }
            for (queue, lists) in &queues {
                let whose = match self.queues.iter().position(|q| q.as_raw() as usize == *queue) {
                    Some(crate::queues::GRAPHICS) => "graphics",
                    Some(_) => "compute",
                    None if self.copy_queue.as_raw() as usize == *queue => "copy",
                    None => "other",
                };
                let Some(at) = lists.iter().position(|(done, _)| !done) else {
                    tracing::error!("device-removed data, {whose} queue: all {} lists done", lists.len());
                    continue;
                };
                for (k, (_, said)) in lists.iter().enumerate().take(at + 8).skip(at.saturating_sub(6)) {
                    tracing::error!("device-removed data, {whose} queue, list {k} of {} (first not done {at}): {said}", lists.len());
                }
            }
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.object().as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.object().as_raw()) == list);
                    // The k-th marker command is the k-th note.
                    // A list of a submission still in flight is not among `runs`: its notes
                    // as it closed.
                    let earlier = if run.is_none() { list.and_then(|l| closed_notes(l as usize)) } else { None };
                    if earlier.is_some() {
                        text.push_str(" (a list closed before, not of this submission)");
                    }
                    let markers: Vec<(u32, String)> = run.map(|r| r.notes.lock().unwrap_or_else(|e| e.into_inner()).clone()).or(earlier).map_or_else(Vec::new, |notes| {
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    } else if let Some(r) = run {
                        let pipelines = r.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log; returns the first
    /// error among them.
    /// Whether the debug layer's messages are read (`LARP_D3D12_DEBUG`), and whether the device
    /// was removed: for tests on the card.
    #[cfg(test)]
    pub(crate) fn checked(&self) -> (bool, bool) {
        // SAFETY: a plain query.
        (self.messages.is_some(), unsafe { self.device.GetDeviceRemovedReason() }.is_err())
    }

    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12 debug layer: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    /// This thread's own view heaps ([`TargetViews`]): the start of each,
    /// render target and depth.
    fn target_views(&self) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_DESCRIPTOR_HANDLE) {
        TARGET_VIEWS.with(|views| {
            let views = views.get_or_init(|| {
                let heap = |kind, count| {
                    // SAFETY: a plain creation on our device.
                    unsafe {
                        self.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: kind,
                            NumDescriptors: count,
                            ..Default::default()
                        })
                    }
                    .unwrap_or_else(|e| fail(format_args!("no heap for a thread's target views ({e})")))
                };
                TargetViews {
                    rtvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, TARGET_SLOTS),
                    dsvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1),
                }
            });
            // SAFETY: plain queries of live heaps.
            unsafe { (views.rtvs.GetCPUDescriptorHandleForHeapStart(), views.dsvs.GetCPUDescriptorHandleForHeapStart()) }
        })
    }

    /// A host render target view of `resource` in this thread's render
    /// target slot `slot` (below [`TARGET_SLOTS`]), valid until it is
    /// recorded or this thread makes another view at that slot
    /// ([`TargetViews`]).
    pub(crate) fn rtv(
        &self,
        slot: u32,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(slot < TARGET_SLOTS, "render target slot {slot}");
        // (A list binds no more targets than there are slots.)
        let slot = slot % TARGET_SLOTS;
        // A view of a mip or slice the host texture does not have is a
        // typed null view instead (`descriptor::host::in_texture`: a render
        // target view's description is laid out as an unordered access
        // view's): the host would draw into memory that is not the
        // texture's.
        let resource = match (resource, desc) {
            (Some(texture), Some(d))
                if !crate::descriptor::host::in_texture(
                    texture,
                    &crate::descriptor::host::view_words(d),
                    2,
                    true,
                ) =>
            {
                None
            }
            _ => resource,
        };
        // SAFETY: a slot of this thread's heap and a live resource, or none
        // with a description (a typed null view).
        unsafe {
            let mut handle = self.target_views().0;
            handle.ptr += (slot * self.rtv_size) as usize;
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// A host depth view of `resource` in this thread's depth slot, valid
    /// until it is recorded or this thread makes another depth view
    /// ([`TargetViews`]).
    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: this thread's depth slot and a live resource.
        unsafe {
            let handle = self.target_views().1;
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }
}

impl HostList {
    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                crate::hostmem::committed(Pool::Diagnostics, &readback, back.as_ref()?);
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                // The head, and the placements the note ends with (`{mem
                // ...}`, which the sums by placement read): a dispatch's
                // note runs to thousands of characters, and cut at 300
                // those sums saw only the shortest notes.
                let full = &notes[i].0;
                let mut text: String = full.chars().take(300).collect();
                if text.len() < full.len()
                    && let Some(at) = full.rfind(" {mem ")
                {
                    text.push_str(&full[at..]);
                }
                (ticks as f64 * 1e3 / frequency.max(1) as f64, text)
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    /// The host list, for a command recorded into it now by the thread that records the list.
    /// The first one since the reset is noted, and opens a list whose reset left it closed
    /// ([`HostList::first_command`]).
    #[inline]
    pub(crate) fn list(&self) -> &ID3D12GraphicsCommandList {
        if self.unused.load(Ordering::Relaxed) {
            self.first_command();
        }
        &self.raw
    }

    /// [`HostList::list`] as `ID3D12GraphicsCommandList7`.
    #[inline]
    pub(crate) fn list7(&self) -> &ID3D12GraphicsCommandList7 {
        if self.unused.load(Ordering::Relaxed) {
            self.first_command();
        }
        &self.raw7
    }

    /// The host list as an object: its name, its address, its place in a submission. Nothing
    /// is recorded through it.
    #[inline]
    pub(crate) fn object(&self) -> &ID3D12GraphicsCommandList {
        &self.raw
    }

    /// [`HostList::object`] as `ID3D12GraphicsCommandList7`.
    #[inline]
    pub(crate) fn object7(&self) -> &ID3D12GraphicsCommandList7 {
        &self.raw7
    }

    /// The first host command since the list's reset.
    #[cold]
    fn first_command(&self) {
        if self.unopened.swap(false, Ordering::Relaxed) {
            self.open();
        }
        // (After the open, which leaves a list unused.)
        self.unused.store(false, Ordering::Relaxed);
    }

    /// Whether the list's reset left it closed and no host command has opened it since
    /// (`LARP_LIST_OPEN_LATE`): it holds no command, and is not sent.
    pub(crate) fn unopened(&self) -> bool {
        self.unopened.load(Ordering::Relaxed)
    }

    pub(crate) fn close(&self) {
        crate::query::close(self);
        self.card_budget_out();
        // The fills held for the close (`crate::fillclose`), on the thread
        // that closes the list.
        self.deferred().at_close.run(true);
        // After everything else the list records.
        self.own_back();
        crate::cardzones::close(self);
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list().EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list().ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        if dred_on() {
            let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner()).clone();
            CLOSED_NOTES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(Default::default)
                .insert(self.raw.as_raw() as usize, notes);
        }
        if self.title {
            open_late::closed();
            if self.unused.load(Ordering::Relaxed) {
                open_late::closed_unused();
            }
        }
        if self.unopened.load(Ordering::Relaxed) {
            // Never opened: there is nothing to close, and no allocator to give back.
            open_late::closed_unopened();
            self.counts.settle();
            self.diag.settle();
            return;
        }
        if let Err(e) = close_list(&self.raw) {
            // Want of memory has had its retries (`close_list`); what
            // is left is an invalid command or a device gone.
            fail(format_args!("a host command list did not close ({e})"));
        }
        self.counts.settle();
        self.diag.settle();
        self.closed_side(LEASE_LIST);
    }

    /// Opens the list for recording on one of this thread's allocators,
    /// with nothing of its last recording kept. Only after the list's last
    /// submission finished (a host list is submitted again only after
    /// that), and with the list closed.
    pub(crate) fn reset(&self) {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        self._alive.used();
        if !crate::perf_flags::opt_list_reuse() || self.dirty.load(Ordering::Relaxed) {
            self.clear();
        }
        if self.title && open_late::on() {
            // The last recording's allocator goes back now, as an open does first; what the
            // list defers from here on is cleared at its next reset, opened or not.
            self.leases.lock().unwrap_or_else(|e| e.into_inner())[LEASE_LIST] = None;
            self.dirty.store(true, Ordering::Relaxed);
            self.unopened.store(true, Ordering::Relaxed);
            self.unused.store(true, Ordering::Relaxed);
        } else {
            self.open();
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    /// [`HostList::reset`] for a list given back ([`HostList::release`]) or
    /// with nothing recorded since: it is opened, and holds nothing of what
    /// it held before.
    pub(crate) fn open(&self) {
        self.unopened.store(false, Ordering::Relaxed);
        self.unused.store(true, Ordering::Relaxed);
        if let Err(e) = self.open_side(LEASE_LIST, &self.raw) {
            fail(format_args!("a host command list did not reset ({e})"));
        }
    }

    /// Once the list's last submission finished, with the list closed: what
    /// it kept for its commands goes, as at [`HostList::reset`], and its
    /// recording, its prelude's and its list behind's give their
    /// allocators back. It stays closed and holds nothing to run
    /// ([`HostList::released`]) until it is opened again.
    pub(crate) fn release(&self) {
        self.unopened.store(false, Ordering::Relaxed);
        self.clear();
        *self.leases.lock().unwrap_or_else(|e| e.into_inner()) = [None, None, None, None];
    }

    /// Whether the list was given back ([`HostList::release`]) and not
    /// opened since: it holds nothing, and its allocator may have been
    /// reset, so it is not to be run.
    pub(crate) fn released(&self) -> bool {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())[LEASE_LIST].is_none()
    }

    /// Opens `list` (this list, its prelude or its list behind: `side`, a
    /// place in [`HostList::leases`]) on one of this thread's allocators;
    /// the side's last recording gives its allocator back first. Only once
    /// the side's last submission has finished.
    fn open_side(&self, side: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        leases[side] = None;
        let lease = crate::submitzones::host(|| crate::allocators::open(crate::allocators::DIRECT, list))?;
        leases[side] = Some(lease);
        if side == LEASE_LIST {
            self.dirty.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// The side `side` was closed ([`HostList::open_side`]).
    fn closed_side(&self, side: usize) {
        if let Some(lease) = &self.leases.lock().unwrap_or_else(|e| e.into_inner())[side] {
            lease.closed();
        }
    }

    /// What the list kept for its last recording goes. Only after the
    /// list's last submission finished.
    fn clear(&self) {
        self._alive.used();
        if crate::tabledirect::on() {
            self.table_holds.release_all();
        }
        self.id.store(fresh_id(), Ordering::Relaxed);
        self.delivery.reset();
        {
            let mut deferred = self.deferred();
            deferred.clear();
            for held in &self.held_lately {
                held.store(0, Ordering::Relaxed);
            }
            self.kept_seen.clear();
        }
        self.pipelines_seen.clear();
        #[cfg(feature = "diagnostics")]
        crate::texlevels::reset(std::ptr::from_ref(self) as usize);
        crate::query::reset(self);
        self.zones.reset();
        self.named.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.away.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_away.store(false, Ordering::Relaxed);
        self.has_barrier.store(false, Ordering::Relaxed);
        self.dirty.store(false, Ordering::Relaxed);
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.twin_forget(None);
        self.late.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_late.store(false, Ordering::Relaxed);
        self.pass_state.store(false, Ordering::Relaxed);
        self.heaps_state.store(false, Ordering::Relaxed);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.repeat.store(0, Ordering::Relaxed);
        self.hudless.store(0, Ordering::Relaxed);
        if let Some(c) = self.card_constants.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            // Every submission of the list has run: the buffer is free, and
            // in the common state again.
            (c.1, c.2) = (0, false);
        }
        self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if dred_on()
            && let Some(map) = CLOSED_NOTES.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            map.remove(&(self.raw.as_raw() as usize));
        }
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            give_chunks(std::mem::take(&mut scratch.chunks));
        }
    }

    /// A command of the title's about to be recorded uses title texture
    /// `resource`, host copy `copy`, in a way that needs legacy state
    /// `wanted` (a target, a depth target read or written, a shader's read
    /// or unordered access, a copy's or resolve's side). The list records
    /// no layout change for it: the title's barriers have the texture in a
    /// layout that holds the use (`crate::barriers`; diagnostics count a
    /// use they do not, `crate::barriers::used`). Noted: that the list
    /// names the texture and whether it writes it ([`Touch`]), and a write
    /// for the copy back (`crate::copyback`). A texture of the layer's own
    /// (an object at a loaded handle) is moved for the use
    /// ([`HostList::own_use`]).
    ///
    /// Whether the use is another than the list's last of the texture: a
    /// write after a read or another write, a read after a write, or the
    /// first ([`Named::last`]).
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn uses(&self, resource: crate::object::This, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) -> bool {
        const DEPTH_STENCIL_FLAG: u32 = 0x2;
        if self.has_late.load(Ordering::Relaxed) {
            self.late_named(copy, false);
        }
        if wanted & WRITE_STATES != 0
            && self.has_twin_kept.load(Ordering::Relaxed)
            && copy.flags() & DEPTH_STENCIL_FLAG != 0
        {
            self.twin_use(copy, wanted);
        }
        let legal = legal_for(copy.flags(), wanted);
        if copy.rest().is_some() {
            self.own_use(copy, wanted);
        }
        if crate::copyback::writes(legal) {
            self.deferred().wrote.entry(resource as usize).or_insert_with(|| copy.clone());
            // Diagnostics: a GPU writer of a texture whose lock writes go
            // into its host copy (`crate::texevents` `lock_written`).
            #[cfg(feature = "diagnostics")]
            copy.note_list_write();
        }
        // (By what the title asks: unordered access to a depth texture,
        // which its host copy's flags do not allow, writes its twin.)
        let write = wanted & WRITE_STATES != 0;
        let class = use_class(wanted);
        let (before, _new) = {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            let before = std::mem::replace(&mut n.last, class);
            if before != class {
                n.seen = 0;
            }
            let new = n.seen & wanted != wanted || wanted == 0 && before != class;
            n.seen |= wanted;
            n.write |= write;
            (before, new)
        };
        // Diagnostics: what the title's barriers say of the texture where
        // the use stands. (Unordered access asked of a depth texture is
        // its twin's: the title has the texture in that layout all the
        // same.)
        #[cfg(feature = "diagnostics")]
        if _new && copy.rest().is_none() {
            const UNORDERED_ACCESS: u32 = 0x8;
            let needed = if wanted == UNORDERED_ACCESS { wanted } else { legal };
            crate::barriers::used(self, resource as usize, needed, std::panic::Location::caller());
        }
        if before == class {
            return false;
        }
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        // (A texture the list names first has no draw of the list that
        // made it readable.)
        if write && before != 0 {
            self.texture_writes.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// How often a texture the list names went from another use to one
    /// that writes it (a target, unordered access, a copy or resolve
    /// destination, a clear): while it and [`HostList::id`] stand, what a
    /// draw did to make a texture readable for its shaders still holds
    /// (`crate::draw`'s `Seen`).
    pub(crate) fn texture_writes(&self) -> u64 {
        self.texture_writes.load(Ordering::Relaxed)
    }

    /// The list's last use of `copy` ([`HostList::uses`]), if it has one:
    /// for what reads a texture inside the list.
    pub(crate) fn last_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        named.get(&(std::sync::Arc::as_ptr(copy) as usize)).map(|n| n.last).filter(|&last| last != 0)
    }

    /// The list's number and how often the last use of a texture it names
    /// changed since: while the key is the same, the last use noted of
    /// every texture is the one noted when the key was read.
    pub(crate) fn uses_key(&self) -> (u64, u64) {
        (self.id(), self.uses_changed.load(Ordering::Relaxed))
    }

    /// A barrier of the title's just read for this list leaves the
    /// subresources `sub` of host texture `copy` in host layout `layout`
    /// (`crate::barriers` `title_groups`); `written`: the title writes
    /// the texture in the layout the entry goes to. Kept for the list's
    /// submission ([`HostList::layouts_submitted`]); the list names the
    /// texture for the order between the host queues ([`Touch`]), as
    /// written where the entry says so.
    /// `discard`: the entry is of the whole texture and ends what it holds
    /// ([`Named::discarded_first`]).
    pub(crate) fn stated(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        sub: [u32; 6],
        layout: u32,
        written: bool,
        discard: bool,
    ) {
        if self.has_late.load(Ordering::Relaxed) {
            self.late_named(copy, discard);
        }
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named
                .entry(std::sync::Arc::as_ptr(copy) as usize)
                .or_insert_with(|| Named { discarded_first: discard, ..Named::of(copy) })
                .write |= written;
        }
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), sub, layout));
    }

    /// The list is submitted, in the title's order: its textures are in
    /// the layouts its barriers leave them in
    /// (`crate::resource::HostTexture::stated`).
    fn layouts_submitted(&self) {
        for (copy, sub, layout) in self.entries.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            copy.stated(*sub, *layout);
        }
    }

    /// The host layout `copy` is in at this point of the list's recording:
    /// the layouts the lists submitted so far left it in
    /// ([`crate::resource::HostTexture::layouts`]) with this list's own
    /// barrier entries of it applied in order. Only a texture of one
    /// subresource (a presented frame's): `None` for any other.
    pub(crate) fn layout_now(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        if copy.shape() != [1, 1, 1] {
            return None;
        }
        let mut layout = copy.layouts().first()?.1;
        for (held, _sub, stated) in self.entries.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if std::sync::Arc::ptr_eq(held, copy) {
                layout = *stated;
            }
        }
        Some(layout)
    }

    /// The host layout this list itself shows subresource `index` of title
    /// texture `copy` to be in at this point of its recording: the one its
    /// last barrier entry that names it goes to; with none, a target's if
    /// the list's last use of the texture is a draw into it, which no other
    /// layout allows. `None` where the list tells neither. What the lists
    /// submitted so far left it in ([`crate::resource::HostTexture::layouts`])
    /// is not taken for it: a list recorded later can be run before this one.
    pub(crate) fn layout_here(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, index: u32) -> Option<u32> {
        const RENDER_TARGET: u32 = 0x4;
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let stated = entries
            .iter()
            .rev()
            .find(|(held, sub, _)| std::sync::Arc::ptr_eq(held, copy) && crate::barriers::names(*sub, copy.shape(), index))
            .map(|&(_, _, layout)| layout);
        drop(entries);
        stated.or_else(|| (self.last_use(copy) == Some(RENDER_TARGET)).then_some(crate::barriers::LAYOUT_RENDER_TARGET))
    }

    /// A texture of the layer's own (`crate::resource::HostTexture::rest`)
    /// is about to be used in this list in a way that needs legacy state
    /// `wanted`: moved there from the state the list has it in, its resting
    /// state where that holds the use. [`HostList::own_back`] brings it
    /// back before the list closes, so every list finds it resting.
    fn own_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let Some(rest) = copy.rest() else { return };
        let wanted = legal_for(copy.flags(), wanted);
        let to = if wanted & !rest == 0 { rest } else { wanted };
        let from = {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            let at = away.iter().position(|(c, _)| std::sync::Arc::ptr_eq(c, copy));
            let from = at.map_or(rest, |at| away[at].1);
            match at {
                _ if from == to => return,
                Some(at) if to == rest => drop(away.swap_remove(at)),
                Some(at) => away[at].1 = to,
                None => {
                    away.push((copy.clone(), to));
                    self.has_away.store(true, Ordering::Relaxed);
                }
            }
            from
        };
        let barrier = transition(&copy.texture, D3D12_RESOURCE_STATES(from as i32), D3D12_RESOURCE_STATES(to as i32));
        // SAFETY: an open list and a live texture.
        unsafe { self.list().ResourceBarrier(&[barrier]) };
    }

    /// Before the close: every texture of the layer's own the list has out
    /// of its resting state goes back to it ([`HostList::own_use`]).
    fn own_back(&self) {
        if crate::perf_flags::opt_list_reuse() && !self.has_away.swap(false, Ordering::Relaxed) {
            return;
        }
        let away = std::mem::take(&mut *self.away.lock().unwrap_or_else(|e| e.into_inner()));
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = away
            .iter()
            .filter_map(|(copy, state)| {
                let rest = copy.rest()?;
                Some(transition(&copy.texture, D3D12_RESOURCE_STATES(*state as i32), D3D12_RESOURCE_STATES(rest as i32)))
            })
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live textures (`away`).
            unsafe { self.list().ResourceBarrier(&barriers) };
        }
    }

    /// The list's commands name the twin of a depth texture (a view of it,
    /// a copy): held until the list is reset, whatever the title releases.
    pub(crate) fn holds_twin(&self, twin: &std::sync::Arc<crate::resource::Twin>) {
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).entry(std::sync::Arc::as_ptr(twin) as usize).or_insert_with(|| twin.clone());
    }

    /// Records the copy of the subresources `sub` of depth texture `depth`
    /// into its colour twin (`colour`) or of the twin's into the depth
    /// texture, the depth texture in the common layout
    /// (`crate::barriers`); the twin from its resting state and back.
    /// False, counted and said once, for a range of a depth texture with a
    /// stencil plane: its planes' twins are copied whole.
    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        colour: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        if twin.through.is_some() && sub != crate::barriers::WHOLE {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_NOT, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    ?sub,
                    "title barriers: one takes a range of a depth texture with a stencil plane into or out of \
                     unordered access; the planes' twins are copied whole, and this one is not (said once; counted)"
                );
            });
            return false;
        }
        self.holds_twin(twin);
        if !colour {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth)).write = true;
        }
        crate::cardzones::own(self, "layer: depth textures and their twins");
        self.own_use(&twin.colour, if colour { COPY_DEST } else { COPY_SOURCE });
        record_twin_copy(&self.list(), depth, twin, sub, colour);
        self.own_use(&twin.colour, UNORDERED_ACCESS);
        true
    }

    /// Behind a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` into UNORDERED_ACCESS: its twin, which the
    /// shaders write and read from here, is given what the texture holds.
    pub(crate) fn twin_in(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        if self.twin_kept_in(depth, twin, sub) {
            crate::resource::TWINS_KEPT[0].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.twin_copy(depth, twin, sub, true) {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_IN, 1);
        }
    }

    /// `LARP_TWIN_KEEP`, at a barrier of the title's into unordered access
    /// (`twin_in`): whether the colour twin already holds what `depth`
    /// does, so its copy is not needed. Either way the colour twin holds
    /// it from here; the depth plane's twin still does if it did and no
    /// command wrote it.
    fn twin_kept_in(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) -> bool {
        if !crate::resource::twin_keep() {
            return false;
        }
        if sub != crate::barriers::WHOLE {
            self.twin_forget(Some(depth));
            return false;
        }
        let (key, twin_key) = (std::sync::Arc::as_ptr(depth) as usize, std::sync::Arc::as_ptr(twin) as usize);
        let mut kept = self.twin_kept.lock().unwrap_or_else(|e| e.into_inner());
        let at = kept.iter().position(|k| k.depth == key);
        let skip = at.is_some_and(|at| {
            let k = &kept[at];
            k.twin == twin_key && k.held & TWIN_COLOUR != 0 && k.written() & TWIN_COLOUR == 0
        });
        let plane = at
            .map(|at| &kept[at])
            .filter(|k| k.twin == twin_key)
            .map_or(0, |k| k.held & !k.written() & TWIN_PLANE);
        let entry = TwinKept { depth: key, twin: twin_key, held: TWIN_COLOUR | plane, wrote: 0, uses: 0, told: 0 };
        match at {
            Some(at) => kept[at] = entry,
            None => kept.push(entry),
        }
        self.has_twin_kept.store(true, Ordering::Relaxed);
        drop(kept);
        // (A draw after this notes its depth target again: `uses` then
        // sees what it does to the texture.)
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        skip
    }

    /// `LARP_TWIN_KEEP`, at a barrier of the title's out of unordered
    /// access (`twin_out`): which copies back are not needed (the colour
    /// twin's, the depth plane's pass): the twin held what the texture
    /// does and no command since named it in an unordered view. Either way
    /// both twins hold what the texture does from here.
    fn twin_kept_out(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) -> u8 {
        if !crate::resource::twin_keep() {
            return 0;
        }
        if sub != crate::barriers::WHOLE {
            self.twin_forget(Some(depth));
            return 0;
        }
        let (key, twin_key) = (std::sync::Arc::as_ptr(depth) as usize, std::sync::Arc::as_ptr(twin) as usize);
        let both = TWIN_COLOUR | if twin.plane.is_some() { TWIN_PLANE } else { 0 };
        let mut kept = self.twin_kept.lock().unwrap_or_else(|e| e.into_inner());
        let at = kept.iter().position(|k| k.depth == key);
        let skip = at
            .map(|at| &kept[at])
            .filter(|k| k.twin == twin_key)
            .map_or(0, |k| k.held & !k.written() & both);
        let entry = TwinKept { depth: key, twin: twin_key, held: both, wrote: 0, uses: 0, told: 0 };
        match at {
            Some(at) => kept[at] = entry,
            None => kept.push(entry),
        }
        self.has_twin_kept.store(true, Ordering::Relaxed);
        drop(kept);
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        skip
    }

    /// A command uses depth texture `copy` in host state `wanted`, which
    /// writes it: unordered access is its twins' (counted, told by the
    /// view in [`HostList::twin_wrote`]); any other write leaves the twins
    /// behind the texture.
    fn twin_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        const UNORDERED_ACCESS: u32 = 0x8;
        if wanted != UNORDERED_ACCESS {
            self.twin_forget(Some(copy));
            return;
        }
        let key = std::sync::Arc::as_ptr(copy) as usize;
        let mut kept = self.twin_kept.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.iter_mut().find(|k| k.depth == key) {
            k.uses += 1;
        }
    }

    /// A command's unordered view of depth texture `copy` names its twins
    /// `planes` ([`crate::resource::twin_view_planes`]), told after the use
    /// ([`HostList::uses`]).
    pub(crate) fn twin_wrote(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, planes: u8) {
        if !self.has_twin_kept.load(Ordering::Relaxed) {
            return;
        }
        let key = std::sync::Arc::as_ptr(copy) as usize;
        let mut kept = self.twin_kept.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.iter_mut().find(|k| k.depth == key) {
            k.wrote |= planes;
            k.told += 1;
        }
    }

    /// The twins of depth texture `copy` (of every one, with `None`) are
    /// no longer known to hold what it does: written, discarded or aliased.
    pub(crate) fn twin_forget(&self, copy: Option<&std::sync::Arc<crate::resource::HostTexture>>) {
        if !self.has_twin_kept.load(Ordering::Relaxed) {
            return;
        }
        let mut kept = self.twin_kept.lock().unwrap_or_else(|e| e.into_inner());
        match copy {
            Some(copy) => {
                let key = std::sync::Arc::as_ptr(copy) as usize;
                kept.retain(|k| k.depth != key);
            }
            None => kept.clear(),
        }
        if kept.is_empty() {
            self.has_twin_kept.store(false, Ordering::Relaxed);
        }
    }

    /// `LARP_TWIN_LATE`, ahead of a barrier of the title's out of unordered
    /// access whose copy back is to be made: whether it is left for later
    /// ([`LateBack`]): a whole texture of one plane, its colour twin copied by
    /// `CopyResource`, left in a defined layout.
    fn twin_late(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        layout: u32,
    ) -> bool {
        if !crate::resource::twin_late()
            || sub != crate::barriers::WHOLE
            || twin.through.is_some()
            || twin.plane.is_some()
            || layout == crate::barriers::LAYOUT_UNDEFINED
        {
            return false;
        }
        self.holds_twin(twin);
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth)).write = true;
        }
        let mut late = self.late.lock().unwrap_or_else(|e| e.into_inner());
        late.retain(|l| !std::sync::Arc::ptr_eq(&l.depth, depth));
        late.push(LateBack { depth: depth.clone(), twin: twin.clone(), layout });
        self.has_late.store(true, Ordering::Relaxed);
        crate::resource::TWINS_LATE[0].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// `LARP_TWIN_LATE`: a command or barrier entry about to be recorded
    /// names texture `copy`. A copy into it this list left for later is
    /// made here, ahead of it; or left out where the entry ends what the
    /// texture holds (`discard`).
    fn late_named(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, discard: bool) {
        let taken = {
            let mut late = self.late.lock().unwrap_or_else(|e| e.into_inner());
            let Some(at) = late.iter().position(|l| std::sync::Arc::ptr_eq(&l.depth, copy)) else { return };
            let taken = late.swap_remove(at);
            if late.is_empty() {
                self.has_late.store(false, Ordering::Relaxed);
            }
            taken
        };
        if discard {
            crate::resource::TWINS_LATE[2].fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.late_inline(&taken);
    }

    /// `LARP_TWIN_LATE`, ahead of a legacy aliasing barrier of the title's:
    /// every copy this list left for later is made.
    pub(crate) fn late_all(&self) {
        if !self.has_late.load(Ordering::Relaxed) {
            return;
        }
        let taken = std::mem::take(&mut *self.late.lock().unwrap_or_else(|e| e.into_inner()));
        self.has_late.store(false, Ordering::Relaxed);
        for l in &taken {
            self.late_inline(l);
        }
    }

    /// Records the [`LateBack`] copy `l` into this list at this point: the
    /// texture from the layout the title's entry left it in to the copy's
    /// and back.
    fn late_inline(&self, l: &LateBack) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_SOURCE: u32 = 0x800;
        let [there, back] =
            crate::barriers::around(&l.depth.texture, crate::barriers::WHOLE, l.layout, crate::barriers::ACCESS_COPY_DEST);
        crate::cardzones::own(self, "layer: depth textures and their twins");
        crate::barriers::record_textures(&self.list(), &[there]);
        self.own_use(&l.twin.colour, COPY_SOURCE);
        record_twin_copy(&self.list(), &l.depth, &l.twin, crate::barriers::WHOLE, false);
        self.own_use(&l.twin.colour, UNORDERED_ACCESS);
        crate::barriers::record_textures(&self.list(), &[back]);
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        crate::resource::TWINS_LATE[1].fetch_add(1, Ordering::Relaxed);
    }

    /// `LARP_TWIN_LATE`, at this list's submission on host queue `queue`,
    /// under the submission lock, before its layouts are applied: of the
    /// copies left for later by the lists submitted before it, those of
    /// textures this list names, each made in a list of the layer's that
    /// runs just before this one, or left out where the list's first
    /// naming ends what the texture holds ([`late_fate`]). A pending copy
    /// whose texture nothing else holds any more (the title released it
    /// and no list names it) goes.
    fn late_before(&self, queue: usize) -> Option<ID3D12CommandList> {
        if !LATE_ANY.load(Ordering::Relaxed) {
            return None;
        }
        let mut make: Vec<LateBack> = Vec::new();
        {
            let mut pending = LATE_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < pending.len() {
                let (l, from) = &pending[i];
                if std::sync::Arc::strong_count(&l.depth) == 1 {
                    drop(pending.swap_remove(i));
                    continue;
                }
                let first = named.get(&(std::sync::Arc::as_ptr(&l.depth) as usize)).map(|n| n.discarded_first);
                match late_fate(first, *from, queue) {
                    LateFate::Keep => i += 1,
                    LateFate::LeaveOut => {
                        crate::resource::TWINS_LATE[2].fetch_add(1, Ordering::Relaxed);
                        drop(pending.swap_remove(i));
                    }
                    LateFate::Make => {
                        let (l, _) = pending.swap_remove(i);
                        // The layer's copy writes the texture ahead of this
                        // list: the list names it as written for the order
                        // between the host queues ([`Touch`]).
                        if let Some(n) = named.get_mut(&(std::sync::Arc::as_ptr(&l.depth) as usize)) {
                            n.write = true;
                        }
                        make.push(l);
                    }
                }
            }
            if pending.is_empty() {
                LATE_ANY.store(false, Ordering::Relaxed);
            }
        }
        if make.is_empty() {
            return None;
        }
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_SOURCE: u32 = 0x800;
        for l in &make {
            self.holds_twin(&l.twin);
        }
        let Some(list) = self.late_side.get_or_init(|| host().and_then(|h| h.prelude_list())).as_ref() else {
            fail(format_args!("no host list for late depth copies"));
        };
        // SAFETY: the side list's last submission has finished (this list's
        // has: a host list is submitted again only after that); the
        // textures are live (this list names them and holds the twins).
        let recorded = unsafe {
            self.open_side(LEASE_LATE, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: depth textures and their twins");
                for l in &make {
                    // Every list submitted so far left the texture in its
                    // layouts: from there to where a copy writes it and back.
                    let (there, back) = crate::barriers::bracket(&l.depth, crate::barriers::ACCESS_COPY_DEST);
                    let rest = l.twin.colour.rest().unwrap_or(UNORDERED_ACCESS);
                    let moves = rest & COPY_SOURCE == 0;
                    crate::barriers::record_textures(list, &there);
                    if moves {
                        list.ResourceBarrier(&[transition(
                            &l.twin.colour.texture,
                            D3D12_RESOURCE_STATES(rest as i32),
                            D3D12_RESOURCE_STATES(COPY_SOURCE as i32),
                        )]);
                    }
                    record_twin_copy(list, &l.depth, &l.twin, crate::barriers::WHOLE, false);
                    if moves {
                        list.ResourceBarrier(&[transition(
                            &l.twin.colour.texture,
                            D3D12_RESOURCE_STATES(COPY_SOURCE as i32),
                            D3D12_RESOURCE_STATES(rest as i32),
                        )]);
                    }
                    crate::barriers::record_textures(list, &back);
                }
                crate::cardzones::layer_close(list);
                close_list(list)
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host list of late depth copies did not record ({e})"));
        }
        self.closed_side(LEASE_LATE);
        crate::resource::TWINS_LATE[1].fetch_add(make.len() as u64, Ordering::Relaxed);
        list.cast().ok()
    }

    /// `LARP_TWIN_LATE`, once this list is taken for submission on host
    /// queue `queue`: the copies it left for later and did not make are
    /// pending from here ([`LATE_PENDING`]), each in place of any pending
    /// for the same texture (none can be: the list named the texture).
    fn late_after(&self, queue: usize) {
        if !self.has_late.load(Ordering::Relaxed) {
            return;
        }
        let late = self.late.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = LATE_PENDING.lock().unwrap_or_else(|e| e.into_inner());
        for l in late.iter() {
            pending.retain(|(p, _)| !std::sync::Arc::ptr_eq(&p.depth, &l.depth));
            pending.push((LateBack { depth: l.depth.clone(), twin: l.twin.clone(), layout: l.layout }, queue));
        }
        if !pending.is_empty() {
            LATE_ANY.store(true, Ordering::Relaxed);
        }
    }

    /// Ahead of a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` out of UNORDERED_ACCESS: the texture is
    /// given what the shaders wrote to its twin. A depth plane's twin is
    /// drawn into the plane by a pass ([`record_plane_pass`]), outside the
    /// title's occlusion queries, the whole texture taken to
    /// DEPTH_STENCIL_WRITE for it and back; the pass leaves the list with
    /// its own state, which the next draw or dispatch replaces with the
    /// title's before it sets anything ([`HostList::pass_state_left`]).
    ///
    /// `layout`: the host layout the title's entry leaves the texture in.
    /// With `LARP_TWIN_LATE`, a copy back that the next commands may not
    /// need is left for later ([`HostList::twin_late`]).
    pub(crate) fn twin_out(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        layout: u32,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        let kept = self.twin_kept_out(depth, twin, sub);
        let plane_kept = twin.plane.is_some() && kept & TWIN_PLANE != 0;
        if plane_kept {
            crate::resource::TWINS_KEPT[1].fetch_add(1, Ordering::Relaxed);
        }
        if kept & TWIN_COLOUR != 0 {
            crate::resource::TWINS_KEPT[0].fetch_add(1, Ordering::Relaxed);
            if twin.plane.is_none() || plane_kept {
                return;
            }
            // The depth plane's pass alone.
            self.holds_twin(twin);
            {
                let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
                named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth)).write = true;
            }
            crate::cardzones::own(self, "layer: depth textures and their twins");
        } else {
            if self.twin_late(depth, twin, sub, layout) {
                return;
            }
            if !self.twin_copy(depth, twin, sub, false) {
                return;
            }
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_OUT, 1);
        }
        let Some(plane) = &twin.plane else { return };
        if plane_kept {
            return;
        }
        crate::query::outside(self, || {
            let [write, back] = crate::barriers::depth_written(depth);
            crate::barriers::record_textures(&self.list(), &[write]);
            self.own_use(plane, PIXEL_SHADER_RESOURCE);
            record_plane_pass(&self.list(), self, &depth.texture, &plane.texture);
            self.own_use(plane, UNORDERED_ACCESS);
            crate::barriers::record_textures(&self.list(), &[back]);
        });
        self.pass_state.store(true, Ordering::Relaxed);
    }

    /// Before a draw or dispatch sets anything on the list: whether the
    /// list holds the state of the pass that draws a depth plane's twin
    /// into the plane ([`HostList::twin_out`]), which the caller replaces
    /// with the title's.
    pub(crate) fn pass_state_left(&self) -> bool {
        self.pass_state.load(Ordering::Relaxed) && self.pass_state.swap(false, Ordering::Relaxed)
    }

    /// An alias pool clear of ours set a descriptor heap of its own on the
    /// list: the next draw or dispatch sets the title's heaps and root
    /// signatures again ([`HostList::heaps_left`]).
    pub(crate) fn note_heaps_left(&self) {
        self.heaps_state.store(true, Ordering::Relaxed);
    }

    /// Before a draw or dispatch sets anything on the list: whether a pass
    /// of ours changed its descriptor heaps since the last one
    /// ([`HostList::note_heaps_left`]).
    pub(crate) fn heaps_left(&self) -> bool {
        self.heaps_state.load(Ordering::Relaxed) && self.heaps_state.swap(false, Ordering::Relaxed)
    }

    /// At submission: the list that runs just before this one with the
    /// fills done on the card ([`fill_late`]), if it has any. What it
    /// reads goes into `noted`.
    fn prelude(&self, noted: &mut PreludeNotes) -> Option<ID3D12CommandList> {
        let _zone = larp_tracy::zone!("list prelude");
        let fills = std::mem::take(&mut *self.card_fills.lock().unwrap_or_else(|e| e.into_inner()));
        noted.read.extend(fills.iter().map(|(_, _, shadow, _, _)| std::sync::Arc::as_ptr(shadow) as usize));
        if fills.is_empty() {
            return None;
        }
        let Some(list) = self.prelude.get_or_init(|| host().and_then(|h| h.prelude_list())).as_ref() else {
            fail(format_args!("no host list for a prelude"));
        };
        // SAFETY: the prelude's last submission has finished (the list's
        // has: a host list is submitted again only after that); the
        // buffers are live.
        let recorded = unsafe {
            self.open_side(LEASE_PRELUDE, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: preludes");
                // Behind what the flights' shaders wrote to the copies,
                // into the scratch (a GPU upload heap's buffer, in the
                // common state, taken to the copy state by the copy),
                // which the list's draws then read.
                FILL_LATE[5].fetch_add(1, Ordering::Relaxed);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    ..Default::default()
                }]);
                let mut chunks: Vec<&ID3D12Resource> = Vec::new();
                for (chunk, at, shadow, from, len) in &fills {
                    list.CopyBufferRegion(chunk, *at, &shadow.buffer, *from, *len);
                    if !chunks.iter().any(|c| c.as_raw() == chunk.as_raw()) {
                        chunks.push(chunk);
                    }
                }
                let read: Vec<D3D12_RESOURCE_BARRIER> = chunks
                    .iter()
                    .map(|c| transition(c, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ))
                    .collect();
                list.ResourceBarrier(&read);
                crate::cardzones::layer_close(list);
                close_list(list)
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host prelude did not record ({e})"));
        }
        self.closed_side(LEASE_PRELUDE);
        // The copies are held by the list's steps until it is reset.
        drop(fills);
        list.cast().ok()
    }

    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if !dred_on() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                // SAFETY: an open list and our query heap.
                unsafe { self.list().EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            self.marker(what, range);
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    /// In a build without diagnostics, with device-removed data on: notes
    /// the program the title's draw or dispatch about to be recorded runs
    /// (`what`: its kind and the pipeline's name), as [`HostList::note_op`]
    /// notes the whole command in a diagnostics build. Called where that
    /// is, so the report reads the two alike; with nothing else noted, a
    /// command of the layer's own has no marker before it.
    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn note_program(&self, what: impl FnOnce() -> String) {
        if dred_on() {
            self.marker(what(), None);
        }
    }

    /// A marker command with `what` as its text, and the text kept in the
    /// order recorded: the runtime's history of a list has the marker
    /// commands and not their texts, so the k-th marker is the k-th note.
    fn marker(&self, what: String, range: Option<(u64, u64)>) {
        let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
        const UNICODE: u32 = 0;
        // SAFETY: an open list; the marker is copied when recorded.
        unsafe {
            self.list().SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
        };
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((what, range));
    }

    /// A submission takes this host list for a title list holding `repeat`.
    pub(crate) fn mark(&self, repeat: Repeat) {
        let bits = u8::from(repeat.syncs) | (u8::from(repeat.again) << 1) | (u8::from(repeat.worked) << 2);
        self.repeat.store(bits, Ordering::Relaxed);
    }

    /// What [`HostList::mark`] was told.
    fn repeat(&self) -> Repeat {
        let bits = self.repeat.load(Ordering::Relaxed);
        Repeat { syncs: bits & 1 != 0, again: bits & 2 != 0, worked: bits & 4 != 0 }
    }

    /// A hudless copy of the colour without the interface was recorded into the list
    /// (`crate::hudless` `before_target_draw`): its id, taken at the submission.
    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    /// The hudless copy the list recorded, if any.
    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    /// As [`HostList::hudless`], taken.
    pub(crate) fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }

    /// Marks this host list as title-owned so `Host::submit` may skip it when untouched.
    pub(crate) fn mark_title(&mut self) {
        self.title = true;
    }

    /// Whether this host list is owned by a title command list (`crate::list`).
    pub(crate) fn is_title(&self) -> bool {
        self.title
    }

    /// Notes that a buffer or global barrier was recorded on this list.
    pub(crate) fn noted_barrier(&self) {
        self.has_barrier.store(true, Ordering::Relaxed);
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no draw or dispatch (the first keeps its pipeline), no copy, clear,
    /// upload or resolve (they defer a step or name a texture), no barrier
    /// of a texture, no bottom-of-pipe write. State set on the list does not count.
    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty())
            {
                return false;
            }
        }
        self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether nothing recorded since the list was opened does any work
    /// (see [`HostList::untouched`]), and no buffer or global barrier or
    /// occlusion query was recorded either: the list may be left out of its
    /// submission. Checked in [`Host::submit`] alongside `had_deferred` from
    /// [`HostList::run_deferred`] to avoid re-locking `self.deferred` after
    /// `at_close.run(false)`.
    fn skippable_after_steps(&self) -> bool {
        !self.has_barrier.load(Ordering::Relaxed)
            && !self.queries.has_work()
            && self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if !pipelines.contains(name) {
            pipelines.insert(name.to_owned());
        }
    }

    /// [`HostList::used_pipeline`] for a pipeline known by its pointer `id` (the host object's),
    /// which the caller holds for the list ([`HostList::keep`]) until it is reset, so no other
    /// object has that address while the list's `pipelines_seen` has it: a pipeline the list
    /// noted before costs one load, with no lock and no hashing of the name. The name is put in
    /// `pipelines` as before whenever the filter does not know the pipeline (the first time, or
    /// after a collision), so the report lists the same names.
    pub(crate) fn used_pipeline_by(&self, id: usize, name: &str) {
        let fast = crate::bindhead::fast();
        if fast && self.pipelines_seen.contains(id) {
            return;
        }
        self.used_pipeline(name);
        if fast {
            self.pipelines_seen.note(id);
        }
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    ///
    /// Each copy is done at submission through the kernel, which reports a
    /// page that is not there instead of faulting (`copy_mapped`), tells
    /// the write watch and the guards, and ends the refreshes gathered so
    /// far: a call into the kernel for some 480 bytes, 14,042 times a frame
    /// in one run (6.8 MB; "moves 19 ms" with the refreshes' own reads).
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        let mut deferred = self.deferred();
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len, from));
        deferred.refreshed.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// `len` bytes of the host copy `shadow` from title
    /// address `address`, copied on the card where the list stands into its
    /// device-local constants buffer: the GPU address of the bytes there (on
    /// 256 bytes, for a constant buffer view), or `None` (no buffer, no room).
    ///
    /// A fill of upload memory reads title memory on the CPU at submission,
    /// and a submission whose fill reads what a flight's shaders write waits
    /// for the flight to land (52-80 ms a frame in the world, one table
    /// constant buffer of 512 bytes). Read on the card, behind the flight (on
    /// the same host queue by its order, on the other by a wait for what the
    /// list's copies on the card read, [`meet`]), those bytes are what the
    /// shaders wrote without the wait; title writes to them reach the copy
    /// first, through its refresh.
    pub(crate) fn card_constants(&self, shadow: &crate::shadow::Shadow, address: u64, len: u64) -> Option<u64> {
        let (buffer, at) = self.card_constants_at(shadow, address, len)?;
        // SAFETY: a live buffer.
        Some(unsafe { buffer.GetGPUVirtualAddress() } + at)
    }

    /// [`Self::card_constants`], as the buffer and the byte in it (on 256
    /// bytes) the copy is at: what a raw view of the bytes is made from (a
    /// table's constants, `crate::draw`).
    pub(crate) fn card_constants_at(
        &self,
        shadow: &crate::shadow::Shadow,
        address: u64,
        len: u64,
    ) -> Option<(ID3D12Resource, u64)> {
        const SIZE: u64 = 1 << 20;
        let host = host()?;
        let offset = shadow.offset_in(address)?;
        if len == 0 || shadow.left(address) < len {
            return None;
        }
        let room = len.next_multiple_of(256);
        let mut c = self.card_constants.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_none() {
            let buffer = host.uav_buffer(Pool::Bind, SIZE)?;
            name(&buffer, || "list constants on the card".into());
            *c = Some((buffer, 0, false));
        }
        let (buffer, used, readable) = c.as_mut()?;
        let buffer: &ID3D12Resource = buffer;
        if *used + room > SIZE {
            return None;
        }
        let at = *used;
        *used += room;
        // Read as a constant buffer (a root view) and through a raw view (a
        // table's constants): every read state a shader's buffer takes.
        let constants = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        // SAFETY: an open list; both buffers are live and the ranges inside
        // them (checked above).
        unsafe {
            if *readable {
                self.list().ResourceBarrier(&[transition(buffer, constants, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            // What shaders of this list wrote to the copy before, first.
            self.list().ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
            self.list().CopyBufferRegion(buffer, at, &shadow.buffer, offset, len);
            self.list().ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, constants)]);
            *readable = true;
            self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).push((
                std::ptr::from_ref(shadow) as usize,
                address as usize,
                (address + len) as usize,
            ));
            Some((buffer.clone(), at))
        }
    }

    /// [`copy_late`], at a title buffer copy the submission's plan takes to
    /// the card: both copies' ranges brought up to date, the destination's
    /// declared written by this submission, and the copy recorded for the
    /// list's prelude.
    fn copy_on_card(
        &self,
        source: &std::sync::Arc<crate::shadow::Shadow>,
        dest: &std::sync::Arc<crate::shadow::Shadow>,
        dst: usize,
        src: usize,
        len: usize,
        batch: &mut Batch,
    ) {
        let (Some(from), Some(to)) = (source.offset_in(src as u64), dest.offset_in(dst as u64)) else {
            return;
        };
        // The source's title bytes around what the flights' shaders write.
        batch.add(source, src, len, Ask::sized(Who::Fill, len as u64));
        // The destination as title memory has it, then declared written:
        // what changes there is found after the flight and put back, as
        // for a shader's write (`Step::GpuWrite`).
        batch.add(dest, dst, len, Ask::sized(Who::Fill, len as u64));
        batch.flush_one(dest);
        {
            let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
            dest.writing(dst, len);
        }
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).push((dest.clone(), dst, len));
        CARD_COPIES.with(|c| {
            c.borrow_mut().push(CardCopy {
                src: source.clone(),
                from,
                dst: dest.clone(),
                to,
                len: len as u64,
            })
        });
    }

    /// The scratch chunk of this list in a GPU upload heap that holds
    /// `[dst, dst + len)`, and the offset there ([`fill_late`]).
    fn fill_chunk(&self, dst: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        let s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        s.chunks
            .iter()
            .find(|(c, size)| c.card && c.data <= dst && dst + len <= c.data + *size as usize)
            .map(|(c, _)| (c.buffer.clone(), (dst - c.data) as u64))
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    /// (Or at the list's close, on the recording thread, for a table's
    /// constant view whose source is in the transient pool:
    /// `crate::fillclose`.)
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        // A piece's address is not memory: its system copy is read
        // (`crate::pieces`).
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        if deferred.at_close.hold(dst as usize, src as usize, len, from) {
            return;
        }
        deferred.copies.push(Step::Fill(dst as usize, src as usize, len, from));
    }

    /// Diagnostics: a bind of `pipeline` names `size` bytes of constants at
    /// title address `address` that the card reads in the heap view
    /// (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn heap_constants(&self, address: u64, size: u32, pipeline: usize) {
        self.deferred().heap_constants.note(address, size, pipeline);
    }

    /// Diagnostics, with the fed heap's check: a bind reads `len` bytes at
    /// title address `address` of the fed heap (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn fed_read(&self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.deferred().fed_reads.note(address, len, ask);
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.refreshed.insert(key) {
            deferred
                .copies
                .push(Step::Refresh(shadow.clone(), address, len, ask));
        }
    }

    /// Heap copies arrive once per distinct shadow, in the same order as
    /// the old refresh_many pass. Keep the normal lifetime and open-upload
    /// tracking, but borrow Deferred once for the entire pass. No callbacks
    /// or other locks while it is borrowed. Diagnostics use owned_use instead.
    /// `room`: the copies to make room for among those held; returns how many were.
    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn defer_heap<'a>(
        &self,
        room: usize,
        ranges: impl Iterator<Item = (&'a std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    ) -> usize {
        let mut d = self.deferred();
        let d = &mut *d;
        d.copies_held.reserve(room);
        let mut held = 0;
        for (shadow, address, bytes) in ranges {
            let copy = std::sync::Arc::as_ptr(shadow) as usize;
            if shadow.only_held() {
                held += 1;
                d.copies_held.entry(copy).or_insert_with(|| shadow.clone());
                self.held_lately[(copy >> 6) % HELD_LATELY].store(copy, Ordering::Relaxed);
                if let Some(object) = shadow.open_upload()
                    && !d.open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object))
                {
                    d.open_uses.push(object.clone());
                }
            } else {
                let len = bytes.min(shadow.left(address)) as usize;
                let at = address as usize;
                if d.refreshed.insert((copy, at, len)) {
                    let ask = Ask::sized(crate::askwhy::Who::HeapViews, bytes);
                    d.copies.push(Step::Refresh(shadow.clone(), at, len, ask));
                }
            }
        }
        held
    }

    /// [`HostList::defer_refresh`] of each of `asks` (copy, address, length,
    /// who asks), under one lock of the list's deferred steps.
    pub(crate) fn defer_refreshes(&self, asks: &[(&std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask)]) {
        if asks.is_empty() {
            return;
        }
        let mut deferred = self.deferred();
        for &(shadow, address, len, ask) in asks {
            let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
            if deferred.refreshed.insert(key) {
                deferred.copies.push(Step::Refresh(shadow.clone(), address, len, ask));
            }
        }
    }

    /// Brings exactly `[address, address + len)` of a buffer's host copy up
    /// to date when the list is submitted, copied whole (`Step::Exact`),
    /// once per range until a title copy intervenes; keeps the copy alive
    /// until the list is reset.
    pub(crate) fn defer_exact(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        // Apart from a plain refresh of the same range.
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len | 1 << 63);
        if deferred.refreshed.insert(key) {
            deferred.copies.push(Step::Exact(shadow.clone(), address, len, ask));
        }
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    ///
    /// With `LARP_ACCESS_GPU_WRITE_ONCE`: once per range until the list's
    /// refreshes are emptied (a title copy, a run), as a refresh is. A
    /// second step of the same range does nothing at submission: its
    /// declare counts once per submission (`Shadow::writing` finds the
    /// range pending and returns), and the copy-back and card plans join
    /// equal ranges.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        // (Apart from a refresh of the same range: its own tag.)
        if crate::access::gpu_write_once()
            && !deferred.refreshed.insert((std::sync::Arc::as_ptr(shadow) as usize, address, len | 1 << 62))
        {
            return;
        }
        deferred.copies.push(Step::GpuWrite(shadow.clone(), address, len));
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    /// For `crate::copyback`: the textures the list moved into a write
    /// state since its reset, by resource, with their host copies.
    pub(crate) fn wrote(&self) -> Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)> {
        self.deferred().wrote.iter().map(|(&k, c)| (k, c.clone())).collect()
    }

    /// For `crate::copyback`: records the list that runs behind the
    /// submission this list ends (`record` fills it) and returns it closed.
    /// As for the prelude, the list is not executing: a host list is
    /// submitted again only once its last submission has run.
    pub(crate) fn record_behind(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<ID3D12CommandList> {
        let list = self.behind.get_or_init(|| host().and_then(|h| h.prelude_list())).as_ref()?;
        // SAFETY: as above; the caller records commands on live objects.
        let recorded = unsafe {
            self.open_side(LEASE_BEHIND, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: copies back behind the lists");
                record(list);
                crate::cardzones::layer_close(list);
                close_list(list)
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host list of texture copies back did not record ({e})"));
        }
        self.closed_side(LEASE_BEHIND);
        list.cast().ok()
    }

    /// For `crate::copyback`: copies into textures' readback buffers
    /// recorded behind this submission of the list, counted once it has run
    /// (`read_backs`).
    pub(crate) fn defer_texture_backs(&self, backs: Vec<crate::copyback::Back>) {
        self.deferred().texture_backs.extend(backs);
    }

    /// For `crate::copyback`: the list declares `[address, address + len)`
    /// of the readback object whose copy is `shadow` written (shader
    /// writes, a copy into it): copied back behind its submission.
    pub(crate) fn note_readback(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address.saturating_add(len);
        if address == end {
            return;
        }
        let mut d = self.deferred();
        match d.readbacks.iter_mut().find(|writes| std::sync::Arc::ptr_eq(&writes.shadow, shadow)) {
            Some(writes) => writes.insert(address, end),
            None => {
                d.readbacks.push(crate::copyback::readbacks::Writes {
                    shadow: shadow.clone(),
                    ranges: vec![(address, end)],
                });
            }
        }
    }

    /// For `crate::copyback`: the readback objects' ranges the list
    /// declared written since its reset ([`HostList::note_readback`]).
    pub(crate) fn readback_writes(&self) -> Vec<crate::copyback::readbacks::Writes> {
        self.deferred().readbacks.clone()
    }

    /// For `crate::copyback`: copies of readback objects recorded behind
    /// this submission of the list, landed once it has run (`read_backs`).
    pub(crate) fn defer_readback_backs(&self, backs: Vec<crate::copyback::readbacks::Back>) {
        self.deferred().readback_backs.extend(backs);
    }

    #[cfg(test)]
    pub(crate) fn land_readbacks_for_test(&self) {
        read_backs(self);
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    /// The list ends at a bottom-of-pipe value write a queue may wait for
    /// (`crate::list`'s cut there): its submission signals the host queue's
    /// fence behind it, and the write counts from that signal.
    pub(crate) fn end_at_write(&self) {
        self.deferred().ends_at_write = true;
    }

    /// Whether [`HostList::end_at_write`] was said since the list's reset.
    pub(crate) fn ends_at_write(&self) -> bool {
        self.deferred().ends_at_write
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset.
    ///
    /// shortcut: one buffer per copy; pool them once uploads are frequent.
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let (buffer, data) = host.upload_buffer(Pool::Upload, size)?;
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), size);
        Some((buffer, data))
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        self.scratch_at(len, false, 256).map(|(_, gpu, data)| (gpu, data))
    }

    /// Room for `words` words of a stage's table lists, which the shader
    /// reads out of the chunk's raw view by their offset: the buffer (lent as
    /// [`Self::scratch_view`] says), their offset in it and the CPU pointer.
    /// On 4 bytes where asked for ([`words_packed`]), else on 256 as a view's
    /// bytes are.
    pub(crate) fn scratch_words(&self, words: usize) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, *mut u32)> {
        let align = if words_packed::on() { 4 } else { 256 };
        let (place, _, data) = self.scratch_at((words as u64).checked_mul(4)?, true, align)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, data.cast()))
    }

    /// As [`Self::scratch`], for a view of the bytes: the buffer they are
    /// in and their offset there, the host GPU address and the CPU pointer.
    ///
    /// The buffer is lent, not counted (no AddRef, and no Release when the
    /// caller is done: a count every recording thread's binds changed
    /// under vkd3d-proton). The list holds it until it is reset or released
    /// (`HostList::clear`: its chunks given back, its uploads let go), and
    /// that is done only with the list closed after its submissions ran,
    /// never while a recording call holds the list: within the caller's
    /// recording call the buffer lives. A caller that keeps it past that
    /// takes a count of its own (`InterfaceRef::to_owned`).
    #[allow(clippy::type_complexity)]
    pub(crate) fn scratch_view(&self, len: u64) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, u64, *mut u8)> {
        let (place, gpu, data) = self.scratch_at(len, true, 256)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, gpu, data))
    }

    /// [`Self::scratch`], on `align` bytes (a power of two; the length is
    /// rounded up to it); with `place`, also the buffer, lent as
    /// [`Self::scratch_view`] says, and the offset in it.
    #[allow(clippy::type_complexity)]
    fn scratch_at(&self, len: u64, place: bool, align: u64) -> Option<(Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64)>, u64, *mut u8)> {
        // SAFETY: a buffer the list holds until its reset or release, which
        // a recording call that borrows the list does not see happen
        // ([`Self::scratch_view`]).
        let lent = |buffer: &ID3D12Resource| unsafe {
            windows::core::InterfaceRef::from_raw(std::ptr::NonNull::new_unchecked(buffer.as_raw()))
        };
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).next_multiple_of(align);
        if len > SCRATCH_CHUNK {
            let (buffer, data) = scratch_buffer(host, len)?;
            name(&buffer, || format!("list scratch {len:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let place = place.then(|| (lent(&buffer), 0));
            self.deferred().hold_upload(buffer, len);
            return Some((place, gpu, data));
        }
        // The chunk in use while `len` fits in what is left of it, else the
        // next one (a list's first chunk may be a small one).
        while s.current < s.chunks.len() && scratch_span(s.used, len, align).1 > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
        }
        if s.current == s.chunks.len() {
            let size = if s.chunks.is_empty() && len <= SCRATCH_FIRST {
                SCRATCH_FIRST
            } else {
                SCRATCH_CHUNK
            };
            let chunk = take_chunk(host, size)?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let (data, gpu) = (s.chunks[s.current].0.data, s.chunks[s.current].0.gpu);
        let at;
        (at, s.used) = scratch_span(s.used, len, align);
        let place = place.then(|| (lent(&s.chunks[s.current].0.buffer), at));
        Some((place, gpu + at, (data + at as usize) as *mut u8))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        // A refusal is not kept for the list's life (`crate::oom`):
        // without a budget the clamp is dropped, so a list first used
        // under pressure would lose it for every frame after.
        let (buffer, data) = self.budget.get_or_try(|| match host().and_then(|h| h.shared_buffer(Pool::Bind, 256)) {
            Some((b, d)) => crate::oom::Attempt::Made((b, d as usize)),
            None => crate::oom::Attempt::Failed,
        })?;
        let card = self.card_budget.get_or_try(|| self.make_card_budget());
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            deferred.copies.push(Step::Host(Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                // Word 0: the budget the last run spent (with the card's
                // copy, as the list's end copied it here).
                let spent = u64::from(words.read_volatile());
                BUDGET_SPENT[0].fetch_max(spent, Ordering::Relaxed);
                if spent >= 1 << 27 {
                    BUDGET_SPENT[1].fetch_add(1, Ordering::Relaxed);
                }
                #[cfg(feature = "diagnostics")]
                for (k, note) in CLAMP_NOTES.iter().enumerate() {
                    note.fetch_add(u64::from(words.add(5 + k).read_volatile()), Ordering::Relaxed);
                }
                // Words 7 and 8: the check of records executed as made
                // (`crate::indirect::record_check`).
                #[cfg(feature = "diagnostics")]
                {
                    let asked = &crate::indirect::EXEMPT_ASKED;
                    asked[0].fetch_add(u64::from(words.add(7).read_volatile()), Ordering::Relaxed);
                    asked[1].fetch_max(u64::from(words.add(8).read_volatile()), Ordering::Relaxed);
                    asked[2].fetch_max(u64::from(words.add(9).read_volatile()), Ordering::Relaxed);
                }
                // Word 10: batched mesh records the ring had no room for
                // (`crate::indirect::mesh_records_batch_args`).
                MESH_GROUPS[2].fetch_add(u64::from(words.add(10).read_volatile()), Ordering::Relaxed);
                // Word 11: the most bytes one batch took in the records buffer.
                MESH_GROUPS[3].fetch_max(u64::from(words.add(11).read_volatile()), Ordering::Relaxed);
                for k in 0..12 {
                    words.add(k).write_volatile(0);
                }
            })));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory, if the list can zero
    /// them itself (`WriteBufferImmediate`). The clamp charges them with
    /// atomics, at least two in a row for every clamp; in mapped memory on
    /// a card of its own each of them crosses the bus.
    fn make_card_budget(&self) -> crate::oom::Attempt<ID3D12Resource> {
        if self.raw.cast::<ID3D12GraphicsCommandList2>().is_err() {
            // No WriteBufferImmediate on this host: never, not a refusal.
            return crate::oom::Attempt::Off;
        }
        let Some(buffer) = host().and_then(|h| h.uav_buffer(Pool::Bind, 256)) else {
            return crate::oom::Attempt::Failed;
        };
        name(&buffer, || "indirect budget".to_owned());
        crate::oom::Attempt::Made(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list().cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            self.list().ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list().ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(card), Some((mapped, _))) = (self.card_budget.get(), self.budget.get()) else {
            return;
        };
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list().ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            // The budget spent too, for the frame line (`BUDGET_SPENT`).
            self.list().CopyBufferRegion(mapped, 0, card, 0, 48);
            self.list().ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        // A piece of a heap of ours (`crate::heaps`): a clamp writes a place
        // of it before the execution it is for fetches there.
        let host = host()?;
        let buffer = crate::heaps::buffer(
            &host.device,
            crate::heaps::Kind::Card,
            Pool::Bind,
            alloc,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .or_else(|| host.uav_buffer(Pool::Bind, alloc))?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    /// A place of `size` bytes in the list's indirect scratch buffer
    /// ([`HostList::indirect_scratch`]) that no earlier clamp of this
    /// recording wrote: from where the last one's ended, in a bigger buffer
    /// when the one in use is full (nothing of this recording read that
    /// one). A clamp's write is ordered after nothing, so it must not land
    /// where an earlier execution of the list fetches. The buffer and the
    /// offset.
    pub(crate) fn indirect_slot(&self, size: u64) -> Option<(ID3D12Resource, u64)> {
        let at = self.deferred().indirect_used;
        let buffer = self.indirect_scratch(at.checked_add(size)?)?;
        self.deferred().indirect_used = at + size;
        Some((buffer, at))
    }

    /// The list uses the buffer object `object` (`crate::bufobj`) while a
    /// write lock on it is open: noted once per object, and counted.
    /// Whether this was the list's first such use of it.
    pub(crate) fn note_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        let mut d = self.deferred();
        if d.open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object)) {
            return false;
        }
        d.open_uses.push(object.clone());
        drop(d);
        #[cfg(feature = "diagnostics")]
        crate::bufobj::used_open(object);
        true
    }

    /// Diagnostics (the repeat check): whether the list noted a use of
    /// `object` under an open write lock ([`HostList::note_open_use`]) not
    /// yet taken.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn noted_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        self.deferred().open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object))
    }

    /// The buffer objects noted by [`HostList::note_open_use`] since the
    /// reset, taken (at the list's submission).
    pub(crate) fn take_open_uses(&self) -> Vec<std::sync::Arc<crate::bufobj::Object>> {
        std::mem::take(&mut self.deferred().open_uses)
    }

    /// What the list's refreshes are at: its number and how often
    /// `refreshed` was emptied since. While the key is the same, a refresh
    /// the list asked for is in `refreshed`.
    pub(crate) fn refresh_key(&self) -> (u64, u64) {
        (self.id(), self.refresh_epoch.load(Ordering::Relaxed))
    }

    /// Diagnostics (the repeat check): whether the list asked a refresh of
    /// `len` bytes at `address` of `shadow` since `refreshed` was last
    /// emptied.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) -> bool {
        self.deferred().refreshed.contains(&(std::sync::Arc::as_ptr(shadow) as usize, address, len))
    }

    /// Holds host copy `shadow` (one whose card buffer is the layer's,
    /// `crate::shadow::Shadow::only_held`) until the list is reset, once
    /// however often it is asked: the copy holds its buffer, and the
    /// submission's plan counts it as read by the list. Whether this was
    /// the list's first hold of it. A copy asked again while it is at its
    /// place in `held_lately` takes no lock (a table's entries ask once per
    /// list and view, `crate::draw`'s `Seen`; root views, vertex buffers
    /// and the heap pass ask at their every use).
    pub(crate) fn hold_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        let copy = std::sync::Arc::as_ptr(shadow) as usize;
        // (A copy is its own line of memory at least: the bits above 6.)
        let lately = &self.held_lately[(copy >> 6) % HELD_LATELY];
        let first = if lately.load(Ordering::Relaxed) == copy {
            false
        } else {
            let mut deferred = self.deferred();
            let first = match deferred.copies_held.entry(copy) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(shadow.clone());
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            lately.store(copy, Ordering::Relaxed);
            first
        };
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(if first { drawstat::COPIES_HELD } else { drawstat::COPIES_HELD_AGAIN }, 1);
        }
        first
    }

    /// Diagnostics (the repeat check): whether the list holds `shadow`.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.deferred().copies_held.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    /// Keeps `object` alive until the list is reset.
    ///
    /// With the fast path (`crate::bindhead`) an object the list kept before is found in
    /// `kept_seen` with no lock. A hit stands for the same object: the reference `kept` holds
    /// keeps it alive until the reset, so its address is nobody else's meanwhile, and the reset
    /// empties the filter with the set. (An address that `first` put in `kept_ids` first is not
    /// kept, as before: the filter only remembers what this function already answered.)
    pub(crate) fn keep(&self, object: &impl Interface) {
        let id = object.as_raw() as usize;
        let fast = crate::bindhead::fast();
        if fast && self.kept_seen.contains(id) {
            crate::meshsteps::keep(true, true);
            return;
        }
        self.keep_locked(&mut self.deferred(), object, fast);
    }

    /// Both objects must live through execution. On both paths
    /// resolve both misses with a single lock, keeping the original sets
    /// authoritative even across filter collisions and mid-list switches.
    #[inline]
    pub(crate) fn keep_pair(&self, pipeline: &impl Interface, root: &impl Interface) {
        if !crate::bindhead::fast() {
            let mut deferred = self.deferred();
            self.keep_locked(&mut deferred, pipeline, false);
            self.keep_locked(&mut deferred, root, false);
            return;
        }
        let p = self.kept_seen.contains(pipeline.as_raw() as usize);
        let r = self.kept_seen.contains(root.as_raw() as usize);
        if p {
            crate::meshsteps::keep(true, true);
        }
        if r {
            crate::meshsteps::keep(true, true);
        }
        if p && r {
            return;
        }
        let mut deferred = self.deferred();
        if !p {
            self.keep_locked(&mut deferred, pipeline, true);
        }
        if !r {
            self.keep_locked(&mut deferred, root, true);
        }
    }

    #[inline]
    fn keep_locked(&self, deferred: &mut Deferred, object: &impl Interface, fast: bool) {
        let id = object.as_raw() as usize;
        // Once per list: a pipeline and its root signature are named at
        // every change of pipeline, and one hold keeps them.
        let inserted = deferred.kept_ids.insert(id);
        crate::meshsteps::keep(false, !inserted);
        if inserted
            && let Ok(object) = object.cast::<windows::core::IUnknown>()
        {
            deferred.kept.push(object);
        }
        if fast {
            self.kept_seen.note(id);
        }
    }

    #[cfg(test)]
    pub(crate) fn pipelines_for_test(&self) -> Vec<String> {
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }

    /// The copies held, and the refreshes asked (copy, address, bytes) in order.
    #[cfg(test)]
    pub(crate) fn heap_asks_for_test(&self) -> (std::collections::BTreeSet<usize>, Vec<(usize, usize, usize)>) {
        let d = self.deferred();
        let steps = d.copies.iter().filter_map(|step| match step {
            Step::Refresh(shadow, at, len, _) => Some((std::sync::Arc::as_ptr(shadow) as usize, *at, *len)),
            _ => None,
        });
        (d.copies_held.keys().copied().collect(), steps.collect())
    }

    #[cfg(test)]
    pub(crate) fn kept_for_test(&self, object: &impl Interface) -> bool {
        self.deferred().kept_ids.contains(&(object.as_raw() as usize))
    }

    /// Whether this is the list's first sight of `id` since its reset: the
    /// address of a thing alive that the list then holds as one
    /// ([`HostList::hold`]), among the objects' own ([`HostList::keep`]).
    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    /// Keeps `thing` until the list is reset (after it has run, or without
    /// running).
    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    /// The title's occlusion queries on the list (`crate::query`).
    pub(crate) fn queries(&self) -> &crate::query::OnList {
        &self.queries
    }

    /// The list's number since its last reset ([`HostList::id`]).
    pub(crate) fn id(&self) -> u64 {
        self.id.load(Ordering::Relaxed)
    }

    /// What `crate::barriers` keeps of the list's draws and barrier calls.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn barrier_marks(&self) -> std::sync::MutexGuard<'_, crate::barriers::Marks> {
        self.barrier_marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write title memory (refreshes after it copy again).
    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.refreshed.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work)));
    }

    /// As [`HostList::defer_host`], recording the title-memory range
    /// `[src, src + len)` read by `work` so late-wait / relay waits for
    /// in-flight writes to that range.
    pub(crate) fn defer_host_read(&self, src: *const u8, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred()
            .copies
            .push(Step::HostRead(src as usize, len, Box::new(work)));
    }

    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges).
    /// Runs deferred host steps on this list and returns whether `deferred`
    /// contained any queued work (checked before `at_close.run(false)` clears
    /// close-time fills).
    fn run_deferred(&self, batch: &mut Batch) -> bool {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        let _zone = larp_tracy::zone!("steps of a list");
        #[cfg(feature = "diagnostics")]
        crate::texlevels::submitted(std::ptr::from_ref(self) as usize, started());
        let had_deferred = {
            let mut deferred = self.deferred();
            let had_work = !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty());
            // Fills held for a close that did not come; with the check,
            // those done at the close against their sources now.
            deferred.at_close.run(false);
            #[cfg(feature = "diagnostics")]
            deferred.at_close.check();
            // Diagnostics: the constants read in the heap view, as a fill
            // done now would copy them.
            #[cfg(feature = "diagnostics")]
            deferred.heap_constants.take();
            // Diagnostics, with the fed heap's check: what the list reads in
            // the fed heap against what went up, before this submission's
            // copies are sent.
            #[cfg(feature = "diagnostics")]
            deferred.fed_reads.check();
            had_work
        };
        // Diagnostics: the pass recorder's executions on the list get their
        // submission (`crate::passrec`).
        #[cfg(feature = "diagnostics")]
        crate::passrec::submitted(self);
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if !had_deferred {
            return false;
        }
        for step in &self.deferred().copies {
            // The profiler's zone of the step, by kind (fine zones).
            let _zone = if larp_tracy::fine() {
                use larp_tracy::location as at;
                larp_tracy::Zone::at(match step {
                    Step::Copy(..) => at!("step: title buffer copy"),
                    Step::Fill(..) => at!("step: fill of upload memory"),
                    Step::Refresh(..) => at!("step: refresh"),
                    Step::Exact(..) => at!("step: exact refresh"),
                    Step::Run(_) => at!("step: work that may write title memory"),
                    Step::Host(_) | Step::HostRead(..) => at!("step: host work"),
                    Step::GpuWrite(..) => at!("step: shader writes declared"),
                })
            } else {
                larp_tracy::Zone::off()
            };
            // Timed only where it is counted (the CPU's copies, fills and
            // steps of ours): most steps are refreshes and shader-write
            // declarations, 14,000 a frame, and a clock read each was part
            // of a run's 2.3% of the submitting thread in the clock.
            let started = matches!(step, Step::Copy(..) | Step::Fill(..) | Step::Run(_) | Step::Host(_) | Step::HostRead(..))
                .then(std::time::Instant::now);
            let since = || started.map_or(0, |s| s.elapsed().as_micros() as u64);
            let copied = match step {
                &Step::Copy(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, behind the flights ([`copy_late`]).
                    if let Some((source, dest, extra)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Copy(a, b, _, _, extra)) => Some((a.clone(), b.clone(), extra.clone())),
                        _ => None,
                    }) {
                        self.copy_on_card(&source, &dest, dst, src, len, batch);
                        CARD_ORDER[0].fetch_add(1, Ordering::Relaxed);
                        CARD_ORDER[1].fetch_add(len as u64, Ordering::Relaxed);
                        // Other copies over the destination's bytes that the
                        // submission refreshes after the copy: the same.
                        for (other, a, b) in &extra {
                            self.copy_on_card(&source, other, *a, src + (a - dst), b - a, batch);
                            CARD_ORDER[8].fetch_add(1, Ordering::Relaxed);
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    batch.title_written();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    // With the submission's one asking: the journal learns it.
                    crate::watch::wrote(dst, len);
                    len
                }
                &Step::Fill(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, in the list's prelude ([`fill_late`]).
                    if let Some((shadow, chunk, at, from)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Fill(shadow, chunk, at, from, ..)) => Some((shadow.clone(), chunk.clone(), *at, *from)),
                        _ => None,
                    }) {
                        // The title's bytes there first (the refresh leaves
                        // what the shaders are writing alone); they go up
                        // ahead of the lists.
                        batch.add(&shadow, src, len, Ask::sized(Who::Fill, len as u64));
                        self.card_fills.lock().unwrap_or_else(|e| e.into_inner()).push((chunk, at, shadow, from, len as u64));
                        FILL_LATE[0].fetch_add(1, Ordering::Relaxed);
                        FILL_LATE[4].fetch_add(len as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    // Its source in place where views the runtime mapped
                    // show it (`crate::safecopy::read`).
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    len
                }
                Step::Refresh(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    // What other copies' shaders write there, from them on
                    // the card behind the flights ([`refresh_late`]): those
                    // bytes closed to this copy's refreshes first (the
                    // refresh leaves them as they are), until this flight
                    // lands.
                    PLANNED.with(|p| {
                        if let Some(Planned::Refresh(pieces)) = p.borrow().get(&(step as *const Step as usize)) {
                            for (source, a, b) in pieces {
                                if let (Some(from), Some(to)) = (source.offset_in(*a as u64), shadow.offset_in(*a as u64)) {
                                    {
                                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                                        shadow.closing(*a, b - a);
                                    }
                                    self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).push((
                                        shadow.clone(),
                                        *a,
                                        b - a,
                                        source.clone(),
                                    ));
                                    CARD_COPIES.with(|c| {
                                        c.borrow_mut().push(CardCopy {
                                            src: source.clone(),
                                            from,
                                            dst: shadow.clone(),
                                            to,
                                            len: (b - a) as u64,
                                        })
                                    });
                                    CARD_ORDER[4].fetch_add((b - a) as u64, Ordering::Relaxed);
                                }
                            }
                            CARD_ORDER[3].fetch_add(1, Ordering::Relaxed);
                            if !shadow.carded() {
                                CARD_ORDER[9].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                    batch.add(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Exact(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    batch.add_exact(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Run(work) | Step::Host(work) | Step::HostRead(_, _, work) => {
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                    }
                    let phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    work();
                    drop(phase);
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, since());
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    if batch.has(shadow) {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RefreshOne);
                        batch.flush_one(shadow);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                    shadow.writing(*address, *len);
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
            };
            PREPARING[0].fetch_add(since(), Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        had_deferred
    }
}

/// A submission's refreshes of host copies run on several threads, a copy
/// to a thread, when a flush holds four or more.
///
/// A submission brings some sixty copies up to date: for each, the pages
/// the title wrote are asked for and read through the kernel into the
/// copy. One after the other on the submitting thread that was the frame
/// line's "copies", 45-50 ms a frame, and the copies have nothing to do
/// with one another: each refresh writes its own copy and its own notes,
/// and reads title memory. So the copies of a flush are spread over the
/// threads kept for the snapshots (`crate::shadow::wide`). The write-watch
/// journal and the guards are behind their own locks, as they are for the
/// title's threads.
const WIDE_FROM: usize = 4;

/// Since the last frame-rate line: flushes spread
/// over threads, their wall time (us), their jobs (a copy each), the jobs'
/// summed time, the longest job of each flush summed, and the time the
/// submitting thread spent in jobs itself.
#[cfg(feature = "diagnostics")]
static WIDE_REFRESH: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// A submission's refreshes not done yet, merged per buffer copy into the
/// range that covers them: done before a step that writes title memory or
/// gives a range to shaders, and before the lists run.
///
/// Also the textures brought up to date in the submission so far: most
/// lists of a world submission sample the same textures, and a texture in
/// physical-page memory is hashed whole each time it is checked. Checked
/// once, it is checked again only after a step that writes title memory.
#[derive(Default)]
struct Batch {
    refreshes: Vec<Gathered>,
    /// Where each copy (by address) is in `refreshes`: the list that makes
    /// the heap's buffers ready adds some 4,100 copies, and searching them
    /// for every refresh of a submission was tens of millions of
    /// comparisons a frame.
    index: FastMap<usize, usize>,
}

/// What a batch has gathered for one copy.
struct Gathered {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// The span that covers its plain refreshes (`Step::Refresh`; `from >
    /// to`: none).
    from: usize,
    to: usize,
    /// The ranges to bring up to date exactly (`Step::Exact`).
    exact: Vec<(usize, usize)>,
    /// With `LARP_ASK_WHY=1`: the plain refreshes (address, bytes, who
    /// asked) and the exact ones (`crate::askwhy`), in order.
    #[cfg(feature = "diagnostics")]
    members: Vec<(usize, usize, Ask)>,
    #[cfg(feature = "diagnostics")]
    exact_members: Vec<(usize, usize, Ask)>,
}

impl Batch {
    /// The copy's entry, made if it has none.
    fn entry(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> &mut Gathered {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let at = match self.index.get(&key) {
            Some(&at) => at,
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push(Gathered {
                    shadow: shadow.clone(),
                    from: usize::MAX,
                    to: 0,
                    exact: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    members: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    exact_members: Vec::new(),
                });
                self.refreshes.len() - 1
            }
        };
        &mut self.refreshes[at]
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let end = address + len;
        let r = self.entry(shadow);
        (r.from, r.to) = (r.from.min(address), r.to.max(end));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// A range of `shadow`'s copy to bring up to date exactly
    /// (`Step::Exact`).
    fn add_exact(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let r = self.entry(shadow);
        r.exact.push((address, address + len));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.exact_members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// Whether a refresh of `shadow`'s copy is gathered.
    fn has(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.index.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    /// Before shaders are given a range of `shadow`'s copy: its pending
    /// refresh is done, the others stay pending.
    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        let Some(at) = self.index.remove(&(std::sync::Arc::as_ptr(shadow) as usize)) else {
            return;
        };
        let gathered = self.refreshes.swap_remove(at);
        // The last entry took its place.
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(std::sync::Arc::as_ptr(&moved.shadow) as usize, at);
        }
        Self::update(gathered);
    }

    /// Brings what was gathered for a copy up to date, timed.
    fn update(gathered: Gathered) {
        let Gathered { shadow, from, to, .. } = &gathered;
        // (Plain refreshes there were: `from` is their lowest address.)
        if from <= to {
            // Why it asks (`crate::askwhy`).
            #[cfg(feature = "diagnostics")]
            let why = !gathered.members.is_empty();
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::begin();
            }
            let started = std::time::Instant::now();
            let copied = shadow.update(*from, to - from);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::end(shadow, *from, *to, &gathered.members, crate::askwhy::Unit::Update);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::range(*from, to - from, us, 0);
            crate::stutter::add(crate::stutter::Work::Copies, us);
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        if !gathered.exact.is_empty() {
            let started = std::time::Instant::now();
            let (ranges, copied, busy) = shadow.take_exact(&gathered.exact);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            crate::rootsize::taken_exact(ranges, copied as u64, busy as u64, us);
            #[cfg(not(feature = "diagnostics"))]
            let _ = (ranges, busy);
            #[cfg(feature = "diagnostics")]
            if !gathered.exact_members.is_empty() {
                let low = gathered.exact.iter().map(|r| r.0).min().unwrap_or(0);
                let high = gathered.exact.iter().map(|r| r.1).max().unwrap_or(0);
                crate::askwhy::end(shadow, low, high, &gathered.exact_members, crate::askwhy::Unit::Exact);
            }
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }

    /// Before a step that writes title memory: pending refreshes are done
    /// first.
    fn title_written(&mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        let _zone = larp_tracy::zone!("flush: refreshes");
        self.index.clear();
        let _phase = crate::vmcalls::enter(if self.refreshes.len() >= WIDE_FROM {
            crate::vmcalls::Phase::RefreshWide
        } else {
            crate::vmcalls::Phase::RefreshSmall
        });
        // One write-watch asking for the copies that lie close together,
        // not one per copy (skipped when `ask_once` already covers the submission).
        let ahead = self.refreshes.len() > 1 && !crate::watch::kept();
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.from <= r.to && !r.shadow.unwatched())
                .map(|r| (r.from, r.to))
                .collect();
            crate::watch::ask_ahead(&ranges);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if self.refreshes.len() >= WIDE_FROM {
            // Each copy on its own, several at a time: a copy's refresh
            // writes that copy and reads title memory, nothing of another's.
            // The time counted is the time it took, not the threads' sum.
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            // Diagnostics ([`WIDE_REFRESH`]): each job's time, the longest,
            // and the submitting thread's own share.
            #[cfg(feature = "diagnostics")]
            let (me, times, n) = (
                std::thread::current().id(),
                std::sync::Arc::new([const { std::sync::atomic::AtomicU64::new(0) }; 3]),
                self.refreshes.len() as u64,
            );
            let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                .refreshes
                .drain(..)
                .map(|gathered| {
                    #[cfg(feature = "diagnostics")]
                    let times = times.clone();
                    Box::new(move || {
                        #[cfg(feature = "diagnostics")]
                        let at = std::time::Instant::now();
                        Self::update(gathered);
                        #[cfg(feature = "diagnostics")]
                        {
                            let us = at.elapsed().as_micros() as u64;
                            times[0].fetch_add(us, Ordering::Relaxed);
                            times[1].fetch_max(us, Ordering::Relaxed);
                            if std::thread::current().id() == me {
                                times[2].fetch_add(us, Ordering::Relaxed);
                            }
                        }
                    }) as Box<dyn FnOnce() + Send>
                })
                .collect();
            crate::shadow::wide_run(jobs);
            #[cfg(feature = "diagnostics")]
            {
                let wall = started.elapsed().as_micros() as u64;
                for (i, v) in [1, wall, n, times[0].load(Ordering::Relaxed), times[1].load(Ordering::Relaxed), times[2].load(Ordering::Relaxed)]
                    .into_iter()
                    .enumerate()
                {
                    WIDE_REFRESH[i].fetch_add(v, Ordering::Relaxed);
                }
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        } else {
            for gathered in self.refreshes.drain(..) {
                Self::update(gathered);
            }
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

/// Copies title memory at submission. The ranges were checked against their
/// resources when recorded, but the title may since have unmapped pages of
/// them (tiled memory, page mappings), which read as zeros here; a title
/// destination (`title_dst`) that is not all mapped is left alone.
///
/// The source is read through the kernel (`ReadProcessMemory`), which
/// reports an unmapped page instead of faulting. Asking `VirtualQuery` first
/// cost about 2 ms per copy in the title's big pools (it walks the page
/// tables to the region's end), which made copies run at 100-200 MB/s.
#[track_caller]
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    let _zone = larp_tracy::zone_fine!("copy of title memory");
    // A title copy to or from a piece's address (`crate::pieces`) is made
    // on the card (`crate::list` `copy_owned`); here it is refused.
    if title_dst && (crate::pieces::holds(dst as u64, len as u64) || crate::pieces::holds(src as u64, len as u64)) {
        crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
        return;
    }
    // Into a live piece's system copy: the piece does not see it (counted).
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::pieces::ours(dst as usize, len, crate::pieces::Ours::TitleCopy);
    }
    // A source in a buffer the GPU owns (`crate::wcheap`): its bytes there
    // are not the GPU's; counted by reader.
    if crate::regions::touches_taken(src as usize, len) {
        crate::regions::stale_read(src as usize, len, std::panic::Location::caller());
    }
    if len == 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, len);
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::regions::into(dst as usize, len);
    }
    // A title destination that is not all mapped is left alone. Asking
    // Windows first (`VirtualQuery`) walks the page tables to the end of
    // the destination's region: in the title's big blocks that is
    // milliseconds a copy, and it was a seventh of the submitting thread's
    // time in gameplay (one run: 71 of 500 looks). The kernel's copy below
    // says the same when it fails, so the question is only asked then.
    // The kernel writes the destination: it must not be guarded. Its
    // consumers are told when this is dropped, at the function's end,
    // whichever way below the bytes went in.
    let _written = title_dst.then(|| {
        // A title copy carried out in title memory: buffer objects of
        // `crate::bufobj`'s class there leave it.
        crate::bufobj::layer_writes(dst as usize, len);
        crate::watch::writing(dst as usize, len)
    });
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    // Into title memory: through the kernel (its protection is the
    // title's, or ours just given back; `crate::safecopy` reads in place
    // only into memory of ours).
    let whole = read_to(src, dst, len, !title_dst);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
    if whole {
        return;
    }
    // The copy failed: a source page is not there, or the destination is
    // not all mapped. Then the destination stays as it is (the kernel may
    // have written its first pages).
    if title_dst && !crate::texture::committed(dst, len) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len, !title_dst);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

/// After a failed bulk read into host memory, skip contiguous holes. Never
/// cache the query across copies: the title may remap the same address.
fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    let _zone = larp_tracy::zone!("read around unmapped pages");
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        // SAFETY: the query inspects an address and fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(remaining);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining, true);
            break;
        }
        // Diagnostics: a guard page in a copy's range (a thread's stack
        // beside title memory), said once per region.
        #[cfg(feature = "diagnostics")]
        if info.State == MEM_COMMIT && info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0 {
            static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.len() < 64 && !said.contains(&(info.AllocationBase as usize)) {
                said.push(info.AllocationBase as usize);
                tracing::debug!(
                    copy = format_args!("{:#x}+{:#x}", src as usize, len),
                    region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
                    allocation = format_args!("{:#x}", info.AllocationBase as usize),
                    "title memory copies: a copy spans a guard page, read as zeros (said once per region, the first 64)"
                );
            }
        }
        // A guard page (a thread's stack beside title memory)
        // holds nothing of the title's GPU data: zeros, without touching it
        // (reading it takes the guard off, or overflows a stack). Two runs
        // found copies of title memory reaching ten guard pages at
        // the bottom of thread stacks (a window at 0, windows in the low
        // heaps), each read through the kernel.
        let guard = info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0;
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS || guard {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            // SAFETY: this path is only used with a writable host destination.
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            // A mapping may change between query and read.
            read_pieces(at, to, n, true);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize, in_place: bool) {
    // Something is unmapped: page by page (64 KiB, then 4 KiB in a piece
    // that fails), zeros for what cannot be read.
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read_to(at as *const u8, to, n, in_place) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read_to(at as *const u8, to, n, in_place) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    // SAFETY: inside the destination, which is mapped.
                    unsafe { to.write_bytes(0, n) };
                }
            });
        }
    });
}

/// The flights in `line`, oldest first.
fn flights_of(line: &Line) -> Vec<&Flight> {
    line.line
        .iter()
        .filter_map(|l| match l {
            Late::Run(flight) => Some(flight),
            _ => None,
        })
        .collect()
}

/// Says `flights` (oldest first, the order they land in; each host queue
/// runs its own in that order): their numbers, then each one's lists in
/// the order they run, each with its
/// pipelines (the title's programs it binds, and of the layer's own passes
/// the host ray-tracing builds and position copies) and, for the
/// first `noted` flights in a diagnostics build, the commands it noted
/// (`LARP_D3D12_DRED`). `what` heads every line; `error` says them as
/// errors, else as warnings.
fn say_flights(flights: &[&Flight], what: &str, noted: usize, error: bool) {
    macro_rules! say {
        ($($t:tt)*) => {
            if error { tracing::error!($($t)*) } else { tracing::warn!($($t)*) }
        };
    }
    let numbers: Vec<u64> = flights.iter().map(|f| f.number).collect();
    say!("{what}: {} flights, oldest first (the order they land in): submissions {numbers:?}", flights.len());
    for (i, f) in flights.iter().enumerate() {
        #[cfg(not(feature = "diagnostics"))]
        let _ = (i, noted);
        for (k, &n) in f.order.iter().enumerate() {
            let Some(list) = f.lists.get(n).map(crate::list::Detached::host) else { continue };
            let pipelines = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
            #[cfg(feature = "diagnostics")]
            let notes = list.notes.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            let count = format!("{} commands noted, ", notes.len());
            #[cfg(not(feature = "diagnostics"))]
            let count = "";
            say!(
                "{what}, submission {} ({} queue, fence {}), list {n} ({} of {} as they run): {count}pipelines {pipelines:?}",
                f.number,
                crate::queues::name(f.queue),
                f.fence,
                k + 1,
                f.order.len()
            );
            #[cfg(feature = "diagnostics")]
            if i < noted {
                for note in notes.iter().take(400) {
                    say!("{what}, submission {}, list {n} command: {}", f.number, note.0.chars().take(6000).collect::<String>());
                }
            }
        }
    }
}

/// Diagnostics: the flights the card has not finished, as the line holds
/// them now, each with its lists' pipelines and host queue, and the first
/// one's noted commands (each host queue runs its flights in order, so the
/// card stands in that one or in the first of the other queue's). Said
/// when a wait for the card does not end ([`wait_card`]).
#[cfg(feature = "diagnostics")]
fn unfinished_flights() {
    let line = line();
    let flights = flights_of(&line);
    if flights.is_empty() {
        tracing::warn!("unfinished: no flight in the line");
        return;
    }
    say_flights(&flights, "unfinished", 1, false);
}

/// Whether the host device has been removed: a plain query, for the
/// sliced waits of [`crate::cardwait`]. With vkd3d-proton's fault report
/// or breadcrumbs on (`VKD3D_CONFIG=fault`, `breadcrumbs`) a removed
/// device's fences stay where they were (its `command.c`,
/// `d3d12_device_removed_unblocks_fences`), so a wait that does not look
/// for the removal would never end.
pub(crate) fn device_removed() -> bool {
    // SAFETY: a plain query.
    host().is_some_and(|host| unsafe { host.device.GetDeviceRemovedReason() }.is_err())
}

/// Native D3D12 uses u64::MAX to report a removed device. Never use that
/// sentinel as proof that an allocator, readback or submission can retire.
fn completed_or_removed(fence: &ID3D12Fence) -> u64 {
    // SAFETY: a plain query of a live fence.
    crate::cardwait::completed_value(unsafe { fence.GetCompletedValue() })
        .unwrap_or_else(|| fail(format_args!("host GPU device removed while querying a fence")))
}

/// Waits for `event`, which the card sets at a fence value: an essential
/// wait of [`crate::cardwait`], said past its grace (with the unfinished
/// flights in a diagnostics build, and whatever `first_warn` adds), the
/// title's watchdog fed while it lasts, a removed device looked for
/// every slice, and a cap (`LARP_CARD_WAIT_MAX_S`) past which the run
/// ends with a report naming the wait. Going on as if the card had
/// finished is never safe here — what was waited for may still be
/// running — so a wait that does not end ends the run, cleanly and
/// named, instead of hanging for ever or letting the title's watchdog
/// end it with nothing said.
fn wait_card(event: HANDLE, what: &'static str) {
    wait_card_saying(event, what, &|| {});
}

/// [`wait_card`], with `first_warn` called at the first saying of a wait
/// that has not ended (a synchronous submission names its lists there).
/// Release fence-wait attribution: one clock read each side of the
/// blocking wait, counted here so every essential wait counts once.
fn wait_card_saying(event: HANDLE, what: &'static str, first_warn: &dyn Fn()) {
    struct Timed(std::time::Instant);
    impl Drop for Timed {
        fn drop(&mut self) {
            let us = self.0.elapsed().as_micros() as u64;
            larp_core::diag::add(larp_core::diag::C::FenceWaits, 1);
            larp_core::diag::add(larp_core::diag::C::FenceWaitUs, us);
            larp_core::diag::max(larp_core::diag::C::FenceWaitMaxUs, us);
        }
    }
    let _timed = Timed(std::time::Instant::now());
    let saying = || {
        #[cfg(feature = "diagnostics")]
        unfinished_flights();
        first_warn();
    };
    // SAFETY: an event of ours, armed on the fence waited for.
    let outcome = unsafe {
        crate::cardwait::wait(event, what, crate::cardwait::Mode::Essential, &device_removed, &saying)
    };
    match outcome {
        crate::cardwait::Outcome::Completed => {}
        crate::cardwait::Outcome::Removed => {
            fail(format_args!("host GPU device removed while {what} waited for the card"));
        }
        crate::cardwait::Outcome::GaveUp { elapsed_ms } => {
            fail(format_args!(
                "{what} waited {elapsed_ms} ms for the card and the fence never signalled \
                 (LARP_CARD_WAIT_MAX_S caps the wait; 0 waits for ever); the device was not \
                 reported removed, so a hung shader, a fence nothing signals, or a GPU \
                 timeout raised far or turned off is what it stood in"
            ));
        }
        crate::cardwait::Outcome::Failed(result) => {
            fail(format_args!("{what} could not wait for the card (WaitForSingleObject: {result:#x})"));
        }
    }
}

/// Reads title memory at `src` into `dst`; false if a page of it is not
/// readable.
#[track_caller]
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    // In a buffer the GPU owns (`crate::wcheap`): counted by reader.
    if crate::regions::touches_taken(src as usize, dst.len()) {
        crate::regions::stale_read(src as usize, dst.len(), std::panic::Location::caller());
    }
    read_title(src, dst)
}

/// [`read_into`] with no count of reads inside buffers the GPU owns: for
/// the one reader that is meant to read them, the upload of a taken
/// buffer's bytes to its copy on the card (`crate::shadow`).
#[track_caller]
pub(crate) fn read_title(src: *const u8, dst: &mut [u8]) -> bool {
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, dst.len());
    read(src, dst.as_mut_ptr(), dst.len())
}

/// Copies `len` bytes from `src` to `dst` unless a source page is not
/// readable.
#[track_caller]
fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    read_to(src, dst, len, true)
}

/// [`read`]; in place ([`crate::safecopy`]) only with `in_place` (the
/// destination is memory of ours) and where the source is known readable.
#[track_caller]
fn read_to(src: *const u8, dst: *mut u8, len: usize, in_place: bool) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // In place, with no call into the system (`crate::safecopy`), where
    // the source is known readable; else the kernel, as before.
    if in_place && crate::safecopy::read(src, dst, len) {
        return true;
    }
    if !in_place {
        crate::safecopy::not_in_place(0, len);
        crate::safecopy::step_read(crate::safecopy::how::TITLE_DST);
    }
    let mut done = 0;
    // SAFETY: the destination is mapped writable memory of `len` bytes; the
    // kernel checks the source.
    // (timed with `crate::vmcalls` in diagnostics builds)
    crate::vmcalls::timed(
        || unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) },
        |_| crate::vmcalls::Vm::Read,
    ) != 0
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The kernel's write into a process's memory, `(process, address,
    /// bytes, length, written out)`: an NTSTATUS, negative when a page of
    /// the range is not there or not writable. It changes no protection.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// [`Host::copy_list_barrier`] for an adapter: off on native AMD, on
/// elsewhere, unless `asked` says `1`/`on` or `0`/`off`.
fn copy_list_barrier_for(amd: bool, wine: bool, asked: Option<&str>) -> bool {
    match asked.map(str::trim) {
        Some("1" | "on") => true,
        Some("0" | "off") => false,
        _ => !(amd && !wine),
    }
}

#[cfg(test)]
mod copy_list_barrier_tests {
    use super::copy_list_barrier_for;

    #[test]
    fn off_only_on_native_amd_unless_asked() {
        assert!(!copy_list_barrier_for(true, false, None));
        assert!(copy_list_barrier_for(true, true, None));
        assert!(copy_list_barrier_for(false, false, None));
        assert!(copy_list_barrier_for(true, false, Some("1")));
        assert!(!copy_list_barrier_for(false, false, Some("0")));
        assert!(!copy_list_barrier_for(true, false, Some("x")));
    }
}

/// Whether we run under Wine (ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

/// Copies host memory into title memory after a submission (what shaders
/// wrote), leaving pages that are not mapped alone.
pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // Under Wine, writes into our own process (`NtWriteVirtualMemory`,
    // `WriteProcessMemory`) are wineserver requests, thousands a second
    // in gameplay behind one busy server thread; a read of our own process
    // is copied in place, and checks that its destination is writable
    // first. So there the write is a read from the host copy into the
    // title page.
    let wine = on_wine();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        let mut done = 0;
        if wine {
            // SAFETY: the source is our mapped host copy; Wine checks the
            // destination before it copies.
            return unsafe {
                ReadProcessMemory(GetCurrentProcess(), from.cast(), at as _, n, &mut done) != 0
            };
        }
        // Elsewhere with the kernel's own call (`NtWriteVirtualMemory`) and
        // not `WriteProcessMemory`, which first asks what the pages are (as
        // `VirtualQuery` does: about 2 ms a call in the title's big pools,
        // see [`copy_mapped`]): putting back what shaders wrote cost
        // 1.2-1.9 s a frame for 430-800 pieces, 2 ms each whatever their
        // size.
        // SAFETY: the source is our mapped host copy; the kernel checks the
        // destination and writes nothing it cannot (the caller opened its
        // guards: `crate::watch::writing`).
        unsafe { NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0 }
    };
    // (timed with `crate::vmcalls` in diagnostics builds)
    let write = |at: usize, n: usize| crate::vmcalls::timed(|| write(at, n), |_| crate::vmcalls::Vm::Write);
    if len == 0 || write(dst as usize, len) {
        return;
    }
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if !write(at, n) {
                    crate::shadow::race(7, || format!("our write into title memory at {at:#x}+{n:#x} failed"));
                }
            });
        }
    });
}

/// Calls `f` with the pieces of `[start, start + len)` cut at multiples of
/// `step`.
fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        // A piece of a heap of ours (`crate::heaps`): a copy fills what is
        // read from it.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::ReadBack,
            pool,
            size,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            note_buffer("read-back", &buffer, size);
            return Some(buffer);
        }
        crate::made::at("read-back buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                note_buffer("read-back", b, size);
            }),
            Err(e) => {
                if crate::oom::is_oom_code(e.code().0) {
                    crate::oom::note_failure("host buffers: no read-back buffer", size);
                } else {
                    tracing::warn!(error = %e, size, "host buffers: no read-back buffer");
                }
                None
            }
        }
    }

    /// A buffer in the upload heap, mapped for writing, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn upload_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        // A piece of a heap of ours (`crate::heaps`): the CPU fills what it
        // sends, so what the piece held before does not matter.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Upload,
            pool,
            size,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live upload buffer, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                note_buffer("upload", &buffer, size);
                return Some((buffer, data.cast()));
            }
        }
        crate::made::at("upload buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("upload", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                larp_core::diag::add(larp_core::diag::C::AllocFailures, 1);
                larp_core::diag::add(larp_core::diag::C::AllocFailureBytes, size);
                if crate::oom::is_oom_code(e.code().0) {
                    crate::oom::note_failure("host buffers: no upload buffer", size);
                } else {
                    tracing::warn!(error = %e, size, "host buffers: no upload buffer");
                }
                None
            }
        }
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

const BUFFERS: u32 = 2;

/// Whether the swap chain was made to present without waiting for the
/// screen's refresh and with tearing allowed (the system says it can:
/// `DXGI_FEATURE_PRESENT_ALLOW_TEARING`). A present that names it goes to the
/// screen when it is made, which a screen of variable refresh follows
/// (G-SYNC, FreeSync); one that does not is held to the fixed refresh, in a
/// window as on the whole screen. Set where the swap chain is made.
static TEARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OVERSIZED_SWAPCHAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The swap chain's flags, at its making and at every resize (which must
/// name them again).
fn swap_chain_flags() -> DXGI_SWAP_CHAIN_FLAG {
    if TEARING.load(Ordering::Relaxed) { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

/// The flags of a present at interval 0 ([`TEARING`]).
pub(crate) fn present_flags() -> DXGI_PRESENT {
    if TEARING.load(Ordering::Relaxed) { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }
}

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    /// With presents sent ahead ([`late`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
}

/// The profiler's plots (`larp_tracy`), at each present: the frame's
/// time and its share of counters, some of which the lines below take
/// every second (`Second`) or every five (`Lines`, diagnostics builds).
/// Each is read at every present and the difference plotted; a counter
/// taken by a line counts from 0 again.
struct Plots {
    at: Option<std::time::Instant>,
    last: [u64; PLOTTED],
}

/// [`Plots::read`]'s figures, and those of them the one-second lines take.
const PLOTTED: usize = 17;
const TAKEN_EACH_SECOND: [usize; 7] = [2, 4, 5, 6, 7, 8, 9];
#[cfg(feature = "diagnostics")]
const TAKEN_BY_LINES: [usize; 7] = [10, 11, 12, 13, 14, 15, 16];

impl Plots {
    fn new() -> Plots {
        Plots { at: None, last: Plots::read() }
    }

    fn read() -> [u64; PLOTTED] {
        let mut v = [0; PLOTTED];
        if !larp_tracy::ON {
            return v;
        }
        v[0] = crate::draw::drawn();
        v[1] = crate::draw::dispatched();
        v[2] = crate::draw::dropped_now();
        v[3] = STARTED.load(Ordering::Relaxed);
        v[4] = SUBMISSION_US[0].load(Ordering::Relaxed);
        v[5] = SUBMISSION_US[1].load(Ordering::Relaxed);
        for i in 0..2 {
            v[6 + i] = PREPARING[i].load(Ordering::Relaxed);
        }
        v[8] = COPY_BACK[0].load(Ordering::Relaxed);
        v[9] = COPY_BACK[1].load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, count};
            for (i, c) in [C::Copies, C::CopyBytes, C::Refreshes, C::RefreshBytes, C::RecordCalls, C::RecordNs, C::WatchUs]
                .into_iter()
                .enumerate()
            {
                v[10 + i] = count(c);
            }
        }
        v
    }

    /// A frame was presented: its plots.
    fn frame(&mut self) {
        if !larp_tracy::ON {
            return;
        }
        let now = Plots::read();
        let d: [f64; PLOTTED] = std::array::from_fn(|i| now[i].saturating_sub(self.last[i]) as f64);
        self.last = now;
        let at = std::time::Instant::now();
        if let Some(before) = self.at.replace(at) {
            larp_tracy::plot!("frame ms", (at - before).as_secs_f64() * 1e3);
        }
        larp_tracy::plot!("draws", d[0]);
        larp_tracy::plot!("dispatches", d[1]);
        larp_tracy::plot!("draws dropped", d[2]);
        larp_tracy::plot!("pipelines being made", crate::pipeline::making() as f64);
        larp_tracy::plot!("submissions", d[3]);
        larp_tracy::plot!("submissions: preparing ms", d[4] / 1e3);
        larp_tracy::plot!("submissions: waiting for the card ms", d[5] / 1e3);
        larp_tracy::plot!("copies ms", d[6] / 1e3);
        larp_tracy::plot!("copies MB", d[7] / 1e6);
        larp_tracy::plot!("copying back ms", d[8] / 1e3);
        larp_tracy::plot!("copying back MB", d[9] / 1e6);
        #[cfg(feature = "diagnostics")]
        {
            larp_tracy::plot!("title copies", d[10]);
            larp_tracy::plot!("title copies MB", d[11] / 1e6);
            larp_tracy::plot!("refreshes", d[12]);
            larp_tracy::plot!("refreshes MB", d[13] / 1e6);
            larp_tracy::plot!("list calls", d[14]);
            larp_tracy::plot!("list calls ms", d[15] / 1e6);
            larp_tracy::plot!("write-watch askings ms", d[16] / 1e3);
        }
    }

    /// The counters `which` were taken (set to 0) by a line.
    fn taken(&mut self, which: &[usize]) {
        for &i in which {
            self.last[i] = 0;
        }
    }
}

mod window;

/// The name the title's window goes by ([`name_window`]).
static WINDOW_NAME: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Names the title's window `name`, in place of the title's own name for it
/// and the frame rate after that. Called before the title runs. (Discord
/// names a program the player adds to their games by its window.)
pub fn name_window(name: &'static str) {
    let _ = WINDOW_NAME.set(name);
}

/// The name [`name_window`] gave, if any.
pub fn window_name() -> Option<&'static str> {
    WINDOW_NAME.get().copied()
}

/// The window's own text, read without a message.
fn window_text(hwnd: HWND) -> Vec<u16> {
    let mut buffer = vec![0u16; 512];
    // SAFETY: a window handle and a buffer of that length.
    let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
    buffer.truncate(n.max(0) as usize);
    buffer
}

/// The frame rate, shown in the window's caption every second (unless
/// [`name_window`] named it) and logged every few seconds.
struct Meter {
    since: std::time::Instant,
    frames: u32,
    report: window::Totals,
    drawn: u64,
    logged: std::time::Instant,
    /// When the frame before was presented, and the times between
    /// presents since the last logged line, in microseconds
    /// ([`Meter::intervals_line`]).
    presented: Option<std::time::Instant>,
    intervals: Vec<u32>,
    /// Scratch for [`Meter::intervals_line`]'s changes from one present
    /// to the next, kept between reports instead of allocated per report.
    steps: Vec<u32>,
    /// Cumulative dropped totals across the one-second swaps, for the
    /// opt-in CSV/flight rows (`larp_core::diag::frame`).
    diag_dropped: u64,
    diag_indirect: u64,
    diag_window_indirect: u64,
    diag_intervals: Vec<u32>,
    stutter: crate::stutter::Frames,
    /// The caption the window had, once read.
    caption: Option<Vec<u16>>,
    plots: Plots,
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            since: now,
            frames: 0,
            report: window::Totals::default(),
            drawn: crate::draw::drawn(),
            logged: now,
            presented: None,
            intervals: Vec::new(),
            steps: Vec::new(),
            diag_dropped: 0,
            diag_indirect: 0,
            diag_window_indirect: 0,
            diag_intervals: Vec::new(),
            stutter: crate::stutter::Frames::new(),
            caption: None,
            plots: Plots::new(),
        }
    }

    /// The line of the times between the title's presents since the last
    /// such line, each taken where the present call returned: how even
    /// the frames reach the screen, which the frame line's average does
    /// not say. The title moves its world by the time its frame before took,
    /// so what shows as uneven motion is the change from
    /// one time to the next.
    fn intervals_line(&mut self) {
        let mut times = std::mem::take(&mut self.intervals);
        let mut steps = std::mem::take(&mut self.steps);
        if times.len() >= 2 {
            let hitches = times.iter().filter(|&&t| t > 50_000).count();
            steps.clear();
            steps.extend(times.windows(2).map(|w| w[0].abs_diff(w[1])));
            // Picked out instead of sorted: this line is formatted on
            // the presenting thread in the report burst, and only five
            // places in each list are read. The index is nearest-rank
            // (`larp_core::frametime`), the same definition as every
            // other fps figure: the old rounded index understated this
            // window's p99 by one frame's place. A window this size
            // supports no low (its 1% low would be k=1, the longest
            // frame), so none is printed here. Permille 0 is the
            // shortest itself.
            fn at(values: &mut [u32], permille: u32) -> f64 {
                let index = if permille == 0 {
                    0
                } else {
                    ((u64::from(permille) * values.len() as u64).div_ceil(1000) as usize - 1)
                        .min(values.len() - 1)
                };
                f64::from(*values.select_nth_unstable(index).1) / 1e3
            }
            tracing::info!(
                "times between title presents over {} intervals (nearest-rank percentiles, this window only; \
                 lows need a pooled capture): shortest {:.1} ms, median {:.1}, 95th percentile {:.1}, 99th \
                 {:.1}, longest {:.1}; change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}; \
                 {} over 50 ms",
                times.len(),
                at(&mut times, 0),
                at(&mut times, 500),
                at(&mut times, 950),
                at(&mut times, 990),
                at(&mut times, 1000),
                at(&mut steps, 500),
                at(&mut steps, 950),
                at(&mut steps, 1000),
                hitches,
            );
        }
        times.clear();
        self.intervals = times;
        steps.clear();
        self.steps = steps;
    }

    /// Counts a presented frame.
    fn frame(&mut self, hwnd: HWND) {
        let now = std::time::Instant::now();
        if let Some(before) = self.presented.replace(now) {
            let us = (now - before).as_micros().min(u128::from(u32::MAX)) as u32;
            self.intervals.push(us);
            self.stutter.frame(us);
        }
        if larp_core::diag::capture_on() {
            let counts = crate::pipeline::host_counts();
            let (making, waiting) = (counts[2], counts[3]);
            larp_core::diag::frame(
                crate::frame::current(),
                self.intervals.last().copied().unwrap_or(0),
                crate::draw::drawn(),
                self.diag_dropped + crate::draw::dropped_now(),
                self.diag_indirect + crate::list::indirect_now(),
                waiting,
                making,
            );
        }
        #[cfg(feature = "diagnostics")]
        tracing::trace!(target: "larp_gpu::frame", token = crate::frame::current(), "present: counted");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        self.frames += 1;
        self.plots.frame();
        crate::overlay::perf::frame();
        crate::cardzones::frame();
        let elapsed = now - self.since;
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        let draws = (drawn - self.drawn) as f64 / frames;
        let count = self.frames;
        (self.since, self.frames, self.drawn) = (now, 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb] = [0, 1].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped_total = crate::draw::take_dropped();
        self.diag_dropped += dropped_total;
        let dropped = dropped_total as f64 / frames;
        self.plots.taken(&TAKEN_EACH_SECOND);
        let indirect_total = crate::list::take_indirect();
        self.diag_indirect += indirect_total;
        self.diag_window_indirect += indirect_total;
        let indirect = indirect_total as f64 / frames;
        self.report.add(count, [draws, cpu, copy_ms, copy_mb, gpu, back_ms, back_mb, dropped, indirect]);
        crate::census::report(frames);
        crate::phases::report(frames);
        crate::safecopy::sizes::report(frames);
        if let Some(sites) = crate::list::take_record_times() {
            let all: u64 = sites.iter().enumerate().filter(|(k, _)| *k != crate::list::SITE_FLUSH && *k < crate::list::SITE_PARTS).map(|(_, s)| s.0).sum();
            let commands: u64 = sites.iter().enumerate().filter(|(k, _)| *k != crate::list::SITE_FLUSH && *k < crate::list::SITE_PARTS).map(|(_, s)| s.1).sum();
            let mut parts: Vec<String> = Vec::new();
            for (k, (ns, n)) in sites.iter().enumerate() {
                if *n > 0 {
                    parts.push(format!(
                        "{} {:.1} ms ({:.0} a frame, {:.1} us each)",
                        crate::list::SITES[k],
                        *ns as f64 / 1e6 / frames,
                        *n as f64 / frames,
                        *ns as f64 / 1e3 / *n as f64
                    ));
                }
            }
            tracing::info!(
                "the title's threads in the layer's commands (LARP_RECORD_TIMES): {:.1} ms a frame over {:.0} commands a frame, all threads together: {}",
                all as f64 / 1e6 / frames,
                commands as f64 / frames,
                parts.join("; ")
            );
        }
        if crate::drawcalls::on() {
            crate::drawcalls::report(frames);
            crate::tablesteps::report(frames);
            crate::tablefill::report(frames);
            open_late::report(frames);
            crate::descriptor::stage::ways::report(frames);
        }
        crate::entrysteps::report(frames);
        crate::thin::report(frames);
        crate::draw::published::report(frames);
        crate::submitwork::report(frames);
        crate::critpath::report(frames);
        crate::tabledirect::report(frames);
        crate::meshsteps::report(frames);
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        larp_core::diag::max(larp_core::diag::C::MeshGroupsHighWater, mesh_largest);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let batch_dropped = MESH_GROUPS[2].swap(0, Ordering::Relaxed);
        let batch_most = MESH_GROUPS[3].swap(0, Ordering::Relaxed);
        if batch_most > 0 && crate::cardzones::times() {
            tracing::info!(
                most_mb = batch_most as f64 / (1 << 20) as f64,
                "mesh records: the most one batch took of the records buffer since the last report"
            );
        }
        if batch_dropped > 0 {
            tracing::warn!(
                batch_dropped,
                "mesh records: batched records the ring had no room for ran empty since the last report (LARP_MESH_RECORDS_BATCH, LARP_MESH_RECORDS_MB)"
            );
        }
        let alloc_dropped = crate::indirect::ALLOC_MISSING_DROPS.swap(0, Ordering::Relaxed);
        if alloc_dropped > 0 {
            tracing::warn!(
                alloc_dropped,
                "mesh records: batched clamps dropped since the last report for want of the allocation buffer (never written through the budget buffer)"
            );
        }
        let [spent, full] = [0, 1].map(|i| BUDGET_SPENT[i].swap(0, Ordering::Relaxed));
        // (also the largest of the run so far: what `LARP_MESH_RECORDS_GROUPS` may be lowered to)
        static LARGEST_EVER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let largest_ever = LARGEST_EVER.fetch_max(mesh_largest, Ordering::Relaxed).max(mesh_largest);
        tracing::info!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} ({largest_ever} so far this run; run: at most 65535; as mesh records, at most {} a \
             record, LARP_MESH_RECORDS_GROUPS), {mesh_groups:.0} groups asked per frame \
             by records clamped for their own draw (alone or replayed); the most of a list's indirect budget one run spent {:.2}%, \
             {full} runs spent all of it (their later records ran empty)",
            crate::indirect::most_record_groups(),
            spent as f64 * 100.0 / f64::from(1u32 << 27),
        );
        #[cfg(feature = "diagnostics")]
        {
            let n = CLAMP_NOTES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
            tracing::debug!(
                "indirect records the clamp bounded per frame: for their own execution {:.1}, the counts of {:.2} of them \
                 changed (bounds or budget)",
                n[1],
                n[0],
            );
        }
        {
            let m = |i: usize| crate::shadow::MAPPED[i].load(Ordering::Relaxed);
            let c = |i: usize| SCRATCH_ON_CARD[i].load(Ordering::Relaxed);
            tracing::debug!(
                "buffers in the card's memory that the CPU maps (GPU upload heaps), since the start: windows outside buffers \
                 {} MB alive ({} made, {} left in the PC's memory for room), {} declarations of \
                 shader writes to them (the CPU reads those over the bus); list scratch {} chunks {} MB",
                m(0) >> 20,
                m(1),
                m(2),
                m(3),
                c(0),
                c(1) >> 20
            );
            let r = crate::shadow::MAPPED_READ.each_ref().map(|r| r.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
            tracing::debug!(
                "  read by the CPU from copies mapped in the card's memory (write-combined, over the bus; each megabyte \
                 costs some tens of milliseconds), MB per frame: snapshots of declared ranges {:.3}, the compare after \
                 the card {:.3}, the landing's merges {:.3}, diagnostics {:.3}",
                r[0],
                r[1],
                r[3],
                r[4],
            );
        }
        {
            let r = crate::shadow::RACE.each_ref().map(|r| r.swap(0, Ordering::Relaxed));
            tracing::debug!(
                "  shader-written bytes at risk since the last line (each kind warned the first 8 times): declared ranges \
                 released while a flight in the air still declared them {} (diagnostics builds), released twice by one \
                 landing {}, snapshots given back with parts not yet taken {}, compares or merges that \
                 found no snapshot {}, merges left with title memory not there {}; snapshot parts taken {}; \
                 4 KiB pieces of our writes into title memory that failed {}",
                r[0],
                r[1],
                r[2],
                r[4],
                r[5],
                r[6],
                r[7],
            );
        }
        late_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::queues::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::safecopy::steps_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fillclose::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::constcheck::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::passrec::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::stage::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::list::dispatch_x_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::skinstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::nullviews::line(frames);
        crate::overlay::perf::second(card_clock_line(frames, ms), copy_mb);
        crate::hostmem::second();
        crate::heapfeed::line(frames);
        copy_line(frames);
        presents_ahead_line();
        crate::shadow::back_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if passes + compares > 0.0 {
                tracing::debug!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up, {compares:.0} compare passes"
                );
            }
        }
        {
            #[cfg(feature = "diagnostics")]
            crate::texture::unfed_line(frames);
            let [changes, waiting, under_way] = [0, 1, 2].map(|i| {
                crate::watch::REMAPS[i].swap(0, Ordering::Relaxed) as f64 / [1.0, 1e3, 1e3][i] / frames
            });
            if changes > 0.0 {
                let [maps, mapped, unmaps, unmapped, cuts, again, faults, late, section, place, singly, joined] =
                    crate::watch::VIEW_CALLS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "changes of title memory's mapping per frame: {changes:.0}, {waiting:.1} ms of them waiting for reads in place, \
                     {under_way:.1} ms under way (each holds the bytes it changes); views mapped {maps:.1} showing {mapped:.1} \
                     pages, taken away {unmaps:.1} showing {unmapped:.1} pages, of them {cuts:.1} for a part only ({again:.1} \
                     pages mapped again) and {joined:.1} to be mapped again as part of a longer view; views that \
                     ended short of the pages asked for: {section:.1} at a page of another section, {place:.1} at a page not at the next place of the section, {singly:.1} pages \
                     mapped one by one over placeholders that would not join; title threads' faults in such a gap: \
                     {faults:.2} waited out, {late:.2} that found the address mapped again; views alive now {}",
                    crate::watch::VIEWS_ALIVE.load(Ordering::Relaxed)
                );
            }
            // The layer's allocator makes no such changes: its own line.
            crate::pager::line(frames);
            crate::mips::line(frames);
            crate::slotfree::line(frames);
            #[cfg(feature = "diagnostics")]
            crate::shows::line();
            #[cfg(feature = "diagnostics")]
            crate::tableslots::line(frames);
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        let [picked_views, picked_copies] =
            [0, 1].map(|i| crate::draw::HEAP_PASS_VIEWS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // The heap pass's tail over the same window: longest pass, its p99
        // bucket, most slots in a pass, longest wait for its lock.
        let (picked_max, picked_slots_max, picked_lock_wait, picked_hist) = crate::draw::take_heap_pass_tail();
        let picked_p99 = crate::draw::heap_pass_p99(&picked_hist, picked_max);
        let dynamic_refused =
            crate::descriptor::host::DYNAMIC_REFUSED.swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Of those, left out (`LARP_TWIN_KEEP`).
        let [copies_kept, planes_kept] =
            [0, 1].map(|i| crate::resource::TWINS_KEPT[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Copies back left for later, made later and left out (`LARP_TWIN_LATE`).
        let [late_left, late_made, late_out] =
            [0, 1, 2].map(|i| crate::resource::TWINS_LATE[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        let span = now - self.logged;
        if span >= std::time::Duration::from_secs(5) {
            self.logged = now;
            let (count, averages) = self.report.take();
            let window_frames = count as f64;
            self.diag_intervals = self.intervals.clone();
            self.intervals_line();
            crate::reflex::line();
            plane_views_line();
            #[cfg(feature = "diagnostics")]
            crate::descriptor::makings_line();
            #[cfg(feature = "diagnostics")]
            tracing::debug!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            {
                use crate::shadow::SMALL;
                let taken: [f64; 2] = std::array::from_fn(|i| SMALL[1 + i].swap(0, Ordering::Relaxed) as f64 / window_frames);
                let merge: [f64; 4] =
                    std::array::from_fn(|i| crate::shadow::MERGE_SETTLES[i].swap(0, Ordering::Relaxed) as f64 / window_frames);
                tracing::debug!(
                    "small title buffers' copies (under the least size of a copy in the card's memory) alive: {} in the \
                     PC's memory; per frame: {:.0} asked for in the card's memory, {:.0} in the PC's memory only; \
                     settles asked by the merge of title bytes under flights' writes, per frame, by why: not \
                     write-watched {:.2}, the journal could not say {:.2}, no snapshot {:.2}, too many changed runs for \
                     copies in the card's memory {:.2}",
                    SMALL[0].load(Ordering::Relaxed),
                    taken[0],
                    taken[1],
                    merge[0],
                    merge[1],
                    merge[2],
                    merge[3],
                );
            }
            {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::debug!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            crate::made::log(window_frames);
            crate::allocators::log(window_frames);
            {
                let frames = window_frames;
                let why = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_PASS_WHY[i].swap(0, Ordering::Relaxed) as f64 / frames);
                let freed = [0, 1].map(|i| crate::descriptor::host::FREED_SLOTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
                // The sweep is a diagnostics build's (`crate::draw`'s pass).
                #[cfg(feature = "diagnostics")]
                let sweep = {
                    let found = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_SWEEP_FOUND[i].load(Ordering::Relaxed));
                    format!(
                        "{:.0} as the sweep's share; slots the sweep found changed that none of those had named, so far: {} \
                         whose view had ended, {} whose memory has no copy any more, {} with a copy where there was none, {} \
                         with another copy, {} reading another range of the same copy",
                        why[4], found[0], found[1], found[2], found[3], found[4],
                    )
                };
                #[cfg(not(feature = "diagnostics"))]
                let sweep = "no sweep in this build";
                tracing::debug!(
                    "buffer views picked by index, looked at per frame by what named them: {:.0} written, {:.0} whose \
                     view a release ended, {:.0} whose memory's host copies changed, {:.0} in a pass over all of them, \
                     {sweep}; view slots the title freed per frame: {:.0}, {:.0} of them holding a buffer view (named as \
                     written)",
                    why[0],
                    why[1],
                    why[2],
                    why[3],
                    freed[0],
                    freed[1],
                );
            }
            tracing::debug!(
                "heap buffer views picked by index per frame: {picked:.1} passes, {picked_ms:.1} ms (longest {:.1} ms, \
                 p99 bucket {:.1} ms, most {picked_slots_max} slots in a pass, longest lock wait {:.2} ms), {picked_views:.0} \
                 buffer views looked at, {picked_copies:.0} host copies refreshed; dynamic slots refused {dynamic_refused:.1} \
                 a frame; texture slots written so far: {placed} \
                 placed, {objects} of objects; buffer views left null as the host would refuse them, so far: {refused}",
                picked_max as f64 / 1e3,
                picked_p99 as f64 / 1e3,
                picked_lock_wait as f64 / 1e3,
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed),
                refused = crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
            );
            tracing::debug!(
                "depth textures with unordered access, so far: {du0} made, bound as depth {du1} times, cleared as depth \
                 {du2} times, unordered views refused {du3} times; depth twins: {} alive, {} depth textures left without \
                 one; per frame: twin copies {twin_to_depth:.1} into depth textures and {twin_to_colour:.1} into twins, \
                 depth planes drawn from their twins {planes:.1}; depth planes not given back to a twin, so far: {}",
                crate::resource::TWINS[0].load(Ordering::Relaxed),
                crate::resource::TWINS[1].load(Ordering::Relaxed),
                crate::resource::PLANES[1].load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
            );
            let [draws, cpu, copy_ms, copy_mb, gpu, back_ms, back_mb, dropped, indirect] = averages;
            let duration_ms = span.as_secs_f64() * 1000.0;
            let fps = window_frames / span.as_secs_f64();
            let ms = duration_ms / window_frames;
            tracing::info!(
                "title {fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} ms preparing: copies {copy_ms:.1} ms {copy_mb:.1} MB; {gpu:.1} ms \
                 on the GPU; {back_ms:.1} ms copying back {back_mb:.1} MB), {draws:.0} draws/frame; dropped per frame: \
                 {dropped:.0} without a host pipeline ({making} being made), {indirect:.0} indirect executions{kept}{exposure}{shadows}",
                making = crate::pipeline::making(),
                shadows = crate::shadowslots::line(elapsed.as_secs_f64()),
                exposure = crate::dlss::exposure_line(),
                kept = {
                    let mut kept = if crate::resource::twin_keep() {
                        format!(
                            "; depth twins per frame (LARP_TWIN_KEEP): copies {:.1} made, {copies_kept:.1} left out; depth \
                             plane passes {planes:.1} made, {planes_kept:.1} left out",
                            twin_to_depth + twin_to_colour
                        )
                    } else {
                        String::new()
                    };
                    if crate::resource::twin_late() {
                        kept.push_str(&format!(
                            "; copies back left for later (LARP_TWIN_LATE) {late_left:.1}, made later {late_made:.1}, \
                             never made {late_out:.1}"
                        ));
                    }
                    kept
                },
            );
            crate::cardzones::report();
            {
                // Release diagnostics summary (PR-1): title intervals
                // are the present-return clock above, generated
                // pictures their own clock, counters per reason.
                let [requested, first, rest, making, waiting] = crate::pipeline::queue_snapshot();
                let drain = larp_core::diag::get(larp_core::diag::C::PipeMade) as f64
                    / span.as_secs_f64().max(0.001);
                let extra = format!(
                    "pipeline_queue[requested={requested} first={first} rest={rest} making_now={making} waiting={waiting} drain_per_s={drain:.1}]"
                );
                let window_indirect = std::mem::take(&mut self.diag_window_indirect);
                tracing::info!(
                    "{}",
                    larp_core::diag::summary(
                        window_frames,
                        &self.diag_intervals,
                        Some(window_indirect),
                        &extra
                    )
                );
            }
            crate::planes::report(window_frames);
            crate::shadow::memory_line();
            crate::threadpol::window(count);
            crate::bindhead::window();
            crate::recordshortcuts::window();
            crate::storageworkers::window();
            crate::scenepass::window(window_frames);
            crate::timeline::window();
            let callbacks = ON_EVERY_REPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for report in callbacks {
                report();
            }
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::log(window_frames);
                let reports = ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for report in reports {
                    report();
                }
                self.plots.taken(&TAKEN_BY_LINES);
                for (why, n) in drops.iter().take(40) {
                    tracing::debug!(
                        "draws dropped without a host pipeline: {:.1} a frame, {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        let mut text: Vec<u16> = if let Some(name) = window_name() {
            let name: Vec<u16> = name.encode_utf16().collect();
            // Named as it was made: only a title that named it again has it written.
            if window_text(hwnd) == name {
                return;
            }
            name
        } else {
            let caption = self.caption.get_or_insert_with(|| window_text(hwnd));
            let text = format!(" | LumeGX title {fps:.0} fps {ms:.1} ms/frame {draws:.0} draws/frame{}{}{}", crate::ambient::title(), crate::exposure::title(), crate::postsweep::title());
            caption.iter().copied().chain(text.encode_utf16()).collect()
        };
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("larp-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

impl Host {
    /// Shows `shown`, a title texture's host copy, as frame `frame` (saved
    /// if captures are on), with the planes `over` laid over it in their
    /// order (`crate::planes`); the window's picture has the size of the
    /// largest of them. The title has handed them to the display, which
    /// on the host is the common layout (`crate::barriers`): the copy and
    /// the draws read them there, bracketed like any of the layer's own at
    /// a submission if they are not. `None` if nothing was shown; else, in
    /// diagnostics builds, whether the frame was black.
    pub(crate) fn present(
        &self,
        shown: &crate::resource::HostTexture,
        over: &[std::sync::Arc<crate::resource::HostTexture>],
        frame: u64,
    ) -> Option<bool> {
        let _zone = larp_tracy::zone!("present: copy and Present");
        let texture = &shown.texture;
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        let Some(format) = swap_format(desc.Format) else {
            tracing::warn!(format = desc.Format.0, "present: a picture of this format cannot be presented");
            return None;
        };
        // The planes laid over the first, each with the format it is read
        // in: its own as the window has it.
        let over: Vec<(&crate::resource::HostTexture, DXGI_FORMAT, u32, u32)> = over
            .iter()
            .filter_map(|plane| {
                // SAFETY: a live resource.
                let of = unsafe { plane.texture.GetDesc() };
                let Some(viewed) = swap_format(of.Format) else {
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::warn!(format = of.Format.0, "present: a plane of this format is not shown (said once)");
                    }
                    return None;
                };
                Some((&**plane, viewed, of.Width as u32, of.Height))
            })
            .collect();
        let own = (desc.Width as u32, desc.Height);
        let (width, height) = over.iter().fold(own, |(w, h), plane| (w.max(plane.2), h.max(plane.3)));
        // The first plane is copied where it has the picture's size and no
        // exposure adjustment is active; otherwise it is drawn through `planes`.
        let whole = own == (width, height)
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport([width, height]).is_none();
        if !over.is_empty() {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    first = ?own,
                    over = ?over.iter().map(|plane| (plane.2, plane.3)).collect::<Vec<_>>(),
                    picture = ?(width, height),
                    frame,
                    "present: the title presents more than one plane; the later ones are blended over the first"
                );
            }
        }
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "swap chain: not made");
                    return None;
                }
            };
        }
        let p = presenter.as_mut()?;
        if (p.width, p.height, p.format) != (width, height, format) {
            // Presents sent ahead hold back buffers until they have run.
            settle_now(WHY_SYNC);
            crate::dlssfg::before_resize();
            // SAFETY: no back buffer is held; every submission was waited for.
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(BUFFERS, width, height, format, swap_chain_flags())
            };
            match resized {
                Ok(()) => {
                    (p.width, p.height, p.format) = (width, height, format);
                    crate::hdr::apply_swap_chain(&p.swap_chain, format);
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "swap chain: buffers made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain: not resized");
                    return None;
                }
            }
        }
        // Frame generation shows the frame itself, behind the frames it
        // generates before it, unless the frame is read back at once.
        let read_now = crate::capture::wanted(frame) || crate::capture::listed(frame);
        let laid: Vec<crate::dlssfg::Over> = over.iter().map(|plane| (plane.0, plane.1)).collect();
        if crate::dlssfg::present(self, &p.swap_chain, shown, &laid, [own.0, own.1], [width, height], format, read_now) {
            p.meter.frame(p.hwnd);
            return Some(false);
        }
        // SAFETY: our swap chain, list and a live source texture.
        unsafe {
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            // Sent ahead ([`late`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            let mut air = 0;
            let slot = if late() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                air = p.ahead.iter().filter(|(_, flown)| *flown > finished).count() as u64;
                p.ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
                    let list = self.new_list().ok()?;
                    list.close();
                    p.ahead.push((list, 0));
                    Some(p.ahead.len() - 1)
                })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            let list = &copy.list();
            // Its card time under its own name; it goes with the
            // submission made of it below (`crate::cardzones::layer`).
            crate::cardzones::layer(list, false, "layer: present, barriers");
            let reads = if whole { crate::barriers::ACCESS_COPY_SOURCE } else { crate::barriers::ACCESS_SHADER_RESOURCE };
            let (mut read, mut unread) = crate::barriers::bracket(shown, reads);
            for plane in &over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_SHADER_RESOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            // XeSS frame generation: the frame's inputs, with the picture before the interface planes as the HUD-less
            // one. Copied whole, that is the title's picture; else it is the back buffer once the first plane is
            // drawn on it scaled, below: Intel's swap chain takes no HUD-less picture of another size than its back
            // buffer (play77, RX 5700 XT: a 1920x1080 picture under a 3840x2160 interface, "hudless and backbuffer
            // resource resolutions must match", every frame paused). As Clancy's port (ka1qux/clancy-larp 3f8aeffe).
            if whole {
                crate::xefg::tag(list, texture, D3D12_RESOURCE_STATE_COPY_SOURCE, [width, height]);
            }
            // The picture: the first plane, then the others over it. With
            // planes drawn, a saved frame is read from the picture.
            let drawn = !whole || !over.is_empty();
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                list.ResourceBarrier(&[transition(&back, *state, next)]);
                *state = next;
            };
            // The fused scene+interface draw (`crate::planes::record_fused`)
            // where it is asked for and can stand in for the two draws:
            // never where XeSS frame generation takes the picture before
            // the interface from the back buffer (its HUD-less tag below),
            // which the fused draw would already have written over.
            let fused = !whole
                && !over.is_empty()
                && crate::planes::fused_asked()
                && !crate::xefg::on();
            let mut fused_done = false;
            if whole {
                crate::cardzones::layer_mark(list, "layer: present, scene copy");
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                list.CopyResource(&back, texture);
            }
            if drawn {
                to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                if fused {
                    crate::cardzones::layer_mark(list, "layer: present, fused scene+interface");
                    fused_done = crate::planes::record_fused(
                        self,
                        list,
                        &back,
                        [width, height],
                        format,
                        texture,
                        format,
                        &over[0].0.texture,
                        over[0].1,
                    );
                }
                if !whole && !fused_done {
                    crate::cardzones::layer_mark(list, "layer: present, scene draw");
                    crate::planes::record(self, list, &back, [width, height], format, texture, format, false);
                    // Taken now (valid only now), before the interface planes go over it; left as a render target.
                    crate::xefg::tag(list, &back, D3D12_RESOURCE_STATE_RENDER_TARGET, [width, height]);
                }
                let rest = if fused_done { &over[1..] } else { &over[..] };
                if !rest.is_empty() {
                    crate::cardzones::layer_mark(list, "layer: present, interface planes");
                }
                for plane in rest {
                    crate::planes::record(self, list, &back, [width, height], format, &plane.0.texture, plane.1, true);
                }
            }
            {
                use crate::planes::PresentPath;
                let path = match (whole, over.is_empty(), fused_done) {
                    (_, _, true) => PresentPath::Fused,
                    (true, true, _) => PresentPath::Copy,
                    (true, false, _) => PresentPath::CopyBlend,
                    (false, true, _) => PresentPath::Draw,
                    (false, false, _) => PresentPath::DrawBlend,
                };
                let over_px: Vec<u64> = over.iter().map(|plane| u64::from(plane.2) * u64::from(plane.3)).collect();
                crate::planes::count_present(
                    path,
                    u64::from(own.0) * u64::from(own.1),
                    &over_px,
                    u64::from(width) * u64::from(height),
                    format,
                );
            }
            let capture = crate::capture::wanted(frame)
                .then(|| {
                    if drawn {
                        to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                        crate::capture::read_back(&self.device, list, &back)
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            if state != D3D12_RESOURCE_STATE_COPY_DEST {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
            }
            // The layer's panel over the frame, if one shows.
            if crate::overlay::shown() {
                crate::cardzones::layer_mark(list, "layer: present, panel");
            }
            let overlay =
                if crate::overlay::shown() { crate::overlay::record(self, list, &back, format, width, height) } else { None };
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() { None } else { crate::capture::probe(&self.device, list, texture) };
            // Diagnostics: rows for the pass recorder's flash detector.
            #[cfg(feature = "diagnostics")]
            let rows = crate::passrec::rows(list, texture, frame);
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
            crate::cardzones::layer_close(list);
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::rows_sent(rows, flown);
            if let Some(panel) = overlay {
                // Until the list that copies from it has run.
                retire(panel);
            }
            if let Some((buffer, footprint)) = capture {
                crate::capture::save_read_back(frame, &buffer, &footprint);
            }
            {
                let _zone = larp_tracy::zone!("swap chain Present");
                // Noted for the stall report: a Present standing in a
                // full swap-chain queue is a wait for the card with no
                // fence of ours to bound, and the report should name it
                // as such rather than show no thread waiting at all.
                let _noted = crate::stall::doing(crate::stall::Doing::Present, frame);
                let called = std::time::Instant::now();
                crate::xefg::before_present();
                presented(p.swap_chain.Present(0, present_flags()));
                crate::xefg::after_present();
                if called.elapsed() >= std::time::Duration::from_secs(5) {
                    tracing::warn!(
                        frame,
                        ms = called.elapsed().as_millis() as u64,
                        "swap chain: Present itself stood that long (a full queue, or the card held up)"
                    );
                }
                if flown != 0 {
                    present_ahead(flown, air, called.elapsed());
                }
            }
            p.meter.frame(p.hwnd);
            #[cfg(feature = "diagnostics")]
            return Some(probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        // SAFETY: plain object creation for our window.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // Presents that the screen's refresh does not hold, where the
            // system has them ([`TEARING`]).
            let tearing = self.caps.tearing;
            let no_tearing = std::env::var("LARP_NO_TEARING")
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
            // Also disable ALLOW_TEARING automatically if swap chain exceeds monitor resolution
            // (e.g., 3840x2160 on a 2560x1440@240Hz DSC display) to prevent No Signal on Alt+Enter.
            let oversized = {
                use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
                #[link(name = "user32")]
                unsafe extern "system" {
                    fn SetThreadDpiAwarenessContext(context: isize) -> isize;
                }
                /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
                const PER_MONITOR: isize = -4;
                // The monitor in its own pixels, as the swap chain's are, whatever
                // the process declared of itself (one that declared nothing is told
                // a monitor scaled by its DPI).
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let was = SetThreadDpiAwarenessContext(PER_MONITOR);
                let known = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool();
                if was != 0 {
                    SetThreadDpiAwarenessContext(was);
                }
                if known {
                    let mw = (mi.rcMonitor.right - mi.rcMonitor.left).max(0) as u32;
                    let mh = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(0) as u32;
                    width > mw || height > mh
                } else {
                    false
                }
            };
            OVERSIZED_SWAPCHAIN.store(oversized, Ordering::Relaxed);
            TEARING.store(!no_tearing && !oversized && tearing, Ordering::Relaxed);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: BUFFERS,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: swap_chain_flags().0 as u32,
                ..Default::default()
            };
            // Intel's XeSS frame generation swap chain where it is asked for and can be
            // made (`crate::xefg`); else ours, and AMD's in its place when asked for
            // (`crate::fsrfg::wrap`): FSR frame generation then shows and paces its
            // frames itself. Where AMD's runtime took ours and failed, ours is made again.
            let swap_chain = match crate::xefg::swap_chain(&factory, &self.device, &self.queues[crate::queues::GRAPHICS], hwnd, &desc) {
                Some(intel) => intel,
                None => {
                    let swap_chain = factory
                        .CreateSwapChainForHwnd(&self.queues[crate::queues::GRAPHICS], hwnd, &desc, None, None)?
                        .cast::<IDXGISwapChain3>()?;
                    match crate::fsrfg::wrap(swap_chain, &self.queues[crate::queues::GRAPHICS]) {
                        Ok(amd) => amd,
                        Err(Some(ours)) => ours,
                        Err(None) => factory
                            .CreateSwapChainForHwnd(&self.queues[crate::queues::GRAPHICS], hwnd, &desc, None, None)?
                            .cast::<IDXGISwapChain3>()?,
                    }
                }
            };
            crate::hdr::apply_swap_chain(&swap_chain, format);
            // DXGI's own Alt+Enter puts the swap chain into its full-screen
            // state, where a flip-model swap chain presents nothing until
            // its buffers are made again for the screen; ours follow the
            // title's picture. The layer takes the key itself
            // ([`alt_enter`]). On the factory the swap chain names as its
            // parent, which is the one whose association counts.
            let associated = swap_chain
                .GetParent::<IDXGIFactory1>()
                .and_then(|parent| parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER));
            if let Err(e) = associated {
                tracing::warn!(error = %e, "window: DXGI still handles Alt+Enter (its full-screen state shows nothing)");
            }
            SHOWN_IN.store(hwnd.0 as usize, Ordering::Release);
            // Apply startup display mode (`LARP_DISPLAY_MODE=borderless|fullscreen|windowed`)
            // asynchronously via PostMessageW to the window thread so we never deadlock the
            // Win32 message loop from the render thread (Issue #31 & Wine PR #23).
            let display_mode = std::env::var("LARP_DISPLAY_MODE")
                .or_else(|_| std::env::var("DARNER_DISPLAY_MODE"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            match display_mode.as_str() {
                "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" => {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(hwnd),
                        WM_APP_BORDERLESS,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                    tracing::info!(
                        mode = %display_mode,
                        "display mode: borderless fullscreen queued on window thread"
                    );
                }
                _ => {}
            }
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(
                width,
                height,
                format = format.0,
                tearing = TEARING.load(Ordering::Relaxed),
                "swap chain: presenting to a window"
            );
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
            })
        }
    }
}

/// A visible top-level window of this process: the one the title made, if
/// it made one.
fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// The window the swap chain shows the picture in; 0 before there is one.
static SHOWN_IN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Client-area dimensions (`[width, height]`) of the window the swap chain presents into.
pub(crate) fn shown_client_size() -> Option<[u32; 2]> {
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    let mut rc = RECT::default();
    // SAFETY: plain client-rect query on the presentation window.
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    let w = (rc.right - rc.left).max(0) as u32;
    let h = (rc.bottom - rc.top).max(0) as u32;
    (w > 0 && h > 0).then_some([w, h])
}

/// The DPI of the monitor the picture's window is on, and the height of the
/// window's client area in that monitor's pixels: for the size of what the
/// layer draws over the picture (`crate::overlay`). Asked as a thread that
/// knows each monitor's DPI, whatever the process declared of itself (one
/// that declared nothing is told 96 and a client area scaled to match).
pub(crate) fn shown_dpi() -> Option<(u32, u32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut std::ffi::c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR: isize = -4;
    /// `MDT_EFFECTIVE_DPI`.
    const EFFECTIVE: u32 = 0;
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: plain queries of a window of this process; the thread's
    // context is put back as it was.
    unsafe {
        let was = SetThreadDpiAwarenessContext(PER_MONITOR);
        let (mut x, mut y) = (0u32, 0u32);
        let asked = GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0, EFFECTIVE, &mut x, &mut y);
        let mut client = RECT::default();
        let sized = GetClientRect(hwnd, &mut client);
        if was != 0 {
            SetThreadDpiAwarenessContext(was);
        }
        (asked >= 0 && y > 0 && sized.is_ok() && client.bottom > client.top).then(|| (y, (client.bottom - client.top) as u32))
    }
}

/// The result of a swap chain's Present: one other than plain success is
/// said once for each result, since a swap chain that shows nothing says
/// why only there.
pub(crate) fn presented(result: windows::core::HRESULT) {
    crate::overlay::perf::presented();
    if result.0 == 0 {
        return;
    }
    static SAID: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&result.0) {
        said.push(result.0);
        tracing::warn!(
            result = format_args!("{:#010x}", result.0 as u32),
            message = %result.message(),
            "swap chain: Present did not plainly succeed (said once per result)"
        );
    }
}

/// What a list notes as its last use of a texture for every use that
/// reads it ([`use_class`]): by shaders through a view (both shader read
/// states), by a depth view that writes no plane (the depth read state),
/// as a copy's or resolve's source. One for every read: a depth texture
/// one draw tests and another's shaders read is used the same way by
/// both.
pub(crate) const TEXTURE_READ: u32 = 0x20 | 0x40 | 0x80;

/// A use that needs legacy state `state` as a list notes it
/// (`HostList::uses`): the state for one that writes the texture,
/// [`TEXTURE_READ`] for one that reads it.
pub(crate) fn use_class(state: u32) -> u32 {
    if state & WRITE_STATES != 0 { state } else { TEXTURE_READ }
}

/// `state` without the bits a host texture's flags `flags` forbid: the
/// console lets the title name states its own resources allow (unordered
/// access on a depth target, whose host copy cannot have both).
pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    // (flag, set or clear forbids, state bits): render target, unordered
    // access, depth, denied shader resource.
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

impl Host {
    /// The card's memory as the system accounts it to this process, in
    /// bytes: the budget and the use of the card's own memory, then of the
    /// PC's memory shared with the card (where the system moves what does
    /// not fit on the card).
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        // The card's budget moved by 256 MB or more since the last look:
        // said at once, with what was in use at the last look, so the log
        // has the moment. (It fell from 11,242 MB to some 10,300 MB with
        // the first world frame in seven runs, and the memory line,
        // seconds later, was the first to show it, with nothing reserved; a
        // small card now reserves its budget, `crate::cardmem::reserve_second`.
        // The swap chain is made once, at the start.)
        static LAST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && own.Budget < last[0] {
            larp_core::diag::add(larp_core::diag::C::BudgetShrinkEvents, 1);
            larp_core::diag::add(larp_core::diag::C::BudgetShrinkBytes, last[0] - own.Budget);
        } else if last[0] != 0 && own.Budget > last[0] {
            larp_core::diag::add(larp_core::diag::C::BudgetGrowEvents, 1);
        }
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::info!(
                "card memory: the system changed its budget from {} MB to {} MB (frame {}); at the last look {} MB of \
                 the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        Some([own.Budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage])
    }

    /// Whether overlapping copy runs go in one copy-queue list ordered by a
    /// `D3D12_BARRIER_TYPE_GLOBAL` barrier; otherwise each run is a submission
    /// of its own, which the queue runs in order. Off on AMD outside Wine: AMD's
    /// driver hangs the device (0x887A0006) on that barrier on the copy queue
    /// (larpcity/larp cf59e5100, #2593). `LARP_COPY_ENHANCED_BARRIER=1`/`0`
    /// forces it either way.
    pub(crate) fn copy_list_barrier(&self) -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let asked = std::env::var("LARP_COPY_ENHANCED_BARRIER").ok();
            let on = copy_list_barrier_for(self.is_amd(), on_wine(), asked.as_deref());
            tracing::info!(on, "copy queue: overlapping copy runs in one list behind a global barrier (LARP_COPY_ENHANCED_BARRIER)");
            on
        })
    }

    /// Whether the host GPU adapter is an AMD GPU (`VendorId == 0x1002`).
    pub(crate) fn is_amd(&self) -> bool {
        self.caps.amd()
    }

    /// The host adapter's PCI vendor and device id, if the adapter can say.
    pub(crate) fn adapter_ids(&self) -> Option<(u32, u32)> {
        self.caps.ids
    }

    /// The host adapter's name as the driver gives it (for the performance
    /// panel); empty if the adapter cannot say.
    pub(crate) fn adapter_name(&self) -> String {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .map(|d| {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                String::from_utf16_lossy(&d.Description[..end]).trim().to_owned()
            })
            .unwrap_or_default()
    }

    /// Both of the system's memory groups for this process, in bytes: for
    /// the card's own memory and then for the PC's memory shared with the
    /// card, the budget, the use, what could still be reserved and what
    /// is reserved (on a small card, `crate::cardmem::reserve_second`).
    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| {
            [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation]
        };
        Some([all(&own), all(&shared)])
    }

    /// Asks the system to keep `bytes` of the card's own memory for this
    /// process (`IDXGIAdapter3::SetVideoMemoryReservation`, the first node,
    /// `crate::cardmem::reserve_second`); 0 gives it back.
    pub(crate) fn reserve_video_memory(&self, bytes: u64) -> windows::core::Result<()> {
        let Some(adapter) = self.adapter.as_ref() else {
            return Err(windows::Win32::Foundation::E_NOINTERFACE.into());
        };
        // SAFETY: a plain call on a live adapter.
        unsafe { adapter.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, bytes) }
    }

    /// Logs [`Self::video_memory_groups`], with `when` it is said.
    pub(crate) fn log_video_memory(&self, when: &str) {
        let Some([own, shared]) = self.video_memory_groups() else {
            return;
        };
        tracing::debug!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved",
            when,
            own[0] >> 20,
            own[1] >> 20,
            own[2] >> 20,
            own[3] >> 20,
            shared[0] >> 20,
            shared[1] >> 20,
            shared[2] >> 20,
            shared[3] >> 20
        );
    }

    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    /// [`Host::shared_buffer`] for a taker that writes every byte it later
    /// reads: a piece of a heap of ours (`crate::heaps`), not zeroed; a
    /// committed one where none can be placed.
    #[track_caller]
    pub(crate) fn shared_scratch(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Shared,
            pool,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live buffer in memory the CPU maps, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                return Some((buffer, data.cast()));
            }
        }
        self.shared_buffer(pool, size)
    }

    /// A buffer in system memory the CPU maps and shaders read and write,
    /// counted in `pool` (`crate::hostmem`); committed, so zeroed.
    #[track_caller]
    pub(crate) fn shared_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        crate::made::at("shared buffer", size);
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("shared", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                if crate::oom::is_oom_code(e.code().0) {
                    crate::oom::note_failure("host buffers: no shared buffer", size);
                } else {
                    tracing::warn!(error = %e, size, "host buffers: no shared buffer");
                }
                None
            }
        }
    }

    /// A buffer in the card's memory that the CPU maps (write-combined, over
    /// the bus: the CPU should write it and not read it) and shaders read,
    /// if the host has such heaps (`GPUUploadHeapSupported`; a large BAR).
    /// Starts in the common state. Counted in `pool` (`crate::hostmem`).
    pub(crate) fn card_mapped_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.card_mapped_buffer_as(pool, size, false)
    }

    /// [`Host::card_mapped_buffer`], with `uav` one shaders may also write
    /// (unordered access).
    pub(crate) fn card_mapped_buffer_as(
        &self,
        pool: Pool,
        size: u64,
        uav: bool,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        // The host's GPU upload heaps, as chosen (`LARP_GPU_UPLOAD_HEAPS`).
        if !self.features.gpu_upload.on {
            return None;
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    note_buffer("mapped in the card's memory", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                if crate::oom::is_oom_code(e.code().0) {
                    crate::oom::note_failure("host buffers: no buffer in the card's memory that the CPU maps", size);
                } else {
                    tracing::warn!(error = %e, size, "host buffers: no buffer in the card's memory that the CPU maps");
                }
                None
            }
        }
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                note_buffer("unordered access", b, size);
            }),
            Err(e) => {
                if crate::oom::is_oom_code(e.code().0) {
                    crate::oom::note_failure("host buffers: no unordered-access buffer", size);
                } else {
                    tracing::warn!(error = %e, size, "host buffers: no unordered-access buffer");
                }
                None
            }
        }
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes (a multiple of
    /// 64 KiB) placed at byte `lead` (a multiple of 64 KiB) of a heap of its
    /// own in the card's memory, `lead + size` bytes, running to its end,
    /// with the heap: the buffer's bytes are the heap's, so a further buffer
    /// placed in the heap shows the same bytes from another first byte
    /// ([`Host::uav_buffer_from`]), also one from below the buffer's.
    /// Zeroed, as a committed buffer is: the heap is new and made zeroed.
    /// The heap is counted in `pool` (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer_in_heap(&self, pool: Pool, size: u64, lead: u64) -> Option<(ID3D12Resource, ID3D12Heap)> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: lead.saturating_add(size).max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        let heap = match made.ok().and(heap) {
            Some(heap) => heap,
            None => {
                tracing::warn!(size, "host buffers: no heap in the card's memory for an unordered-access buffer");
                return None;
            }
        };
        crate::hostmem::heap(pool, &heap);
        let buffer = self.uav_buffer_from(&heap, lead, size)?;
        note_buffer("unordered access, over a heap of its own", &buffer, size);
        Some((buffer, heap))
    }

    /// [`Host::uav_buffer_in_heap`], with the heap in card memory the CPU maps
    /// (`D3D12_HEAP_TYPE_GPU_UPLOAD`, where the host has it: a large BAR) and
    /// the buffer mapped: its first byte for the CPU, write-combined (to be
    /// written, not read). `None` where the host has no such heaps or one
    /// could not be made.
    #[track_caller]
    pub(crate) fn uav_buffer_in_mapped_heap(
        &self,
        pool: Pool,
        size: u64,
        lead: u64,
    ) -> Option<(ID3D12Resource, ID3D12Heap, *mut u8)> {
        // As [`Host::card_mapped_buffer_as`]: the one answer of `crate::caps`.
        if !self.features.gpu_upload.on {
            tracing::info!("host buffers: no card memory the CPU maps (GPUUploadHeapSupported off); the buffer is fed by copies");
            return None;
        }
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: lead.saturating_add(size).max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        let heap = match made.ok().and(heap) {
            Some(heap) => heap,
            None => {
                tracing::warn!(size, "host buffers: no heap in card memory the CPU maps; the buffer is fed by copies");
                return None;
            }
        };
        crate::hostmem::heap(pool, &heap);
        let buffer = self.uav_buffer_from(&heap, lead, size)?;
        let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: a buffer of a CPU-visible heap; mapped for the run (no range read).
        let mapped = unsafe { buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data)) };
        if mapped.is_err() || data.is_null() {
            tracing::warn!(size, "host buffers: a buffer in card memory the CPU maps could not be mapped; fed by copies");
            return None;
        }
        note_buffer("unordered access, over a CPU-mapped heap of its own", &buffer, size);
        Some((buffer, heap, data.cast()))
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes placed at byte
    /// `from` (a multiple of 64 KiB) of `heap`, a heap of
    /// [`Host::uav_buffer_in_heap`]'s: it takes no memory of its own and
    /// shows the heap's bytes from `from` on.
    pub(crate) fn uav_buffer_from(&self, heap: &ID3D12Heap, from: u64, size: u64) -> Option<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation in a live heap.
        let made =
            unsafe { self.device.CreatePlacedResource(heap, from, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, from, size, "host buffers: no unordered-access buffer placed in its heap");
                None
            }
        }
    }
}

/// For adapters without device-removed data (the software one): the last
/// commands each list of the failed submission noted (with
/// `LARP_D3D12_DRED`).
fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    for (i, r) in runs.iter().enumerate() {
        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
        for (n, _) in notes.iter().rev().take(6).rev() {
            text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
        }
    }
    text
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads.
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`, `HostList::note_program`: with
/// device-removed data on).
fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    // (the enhanced barriers the lists record, `Barrier`, are op 45)
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| {
        *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER || op.0 == 45
    };
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // The marker a command of ours with none of its own comes under: the
    // last one before it, and how many markers (noted commands) came first.
    let owner = |i: usize| -> String {
        let Some(m) = history[..i].iter().rposition(|op| *op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER) else {
            return "no marker before it".into();
        };
        let nth = history[..m].iter().filter(|op| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER).count();
        let what = markers.iter().find(|(at, _)| *at as usize == m).map_or("", |(_, s)| s.as_str());
        let what: String = what.chars().take(240).collect();
        format!("no marker; under note {nth} (command {m}): {what}")
    };
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th.
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or_else(|| owner(i), |(_, s)| s.clone());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
        // The program of the command the list stopped at, for the learned lists
        // (`shader_cache::learn_from_removal`, `records_learned::learn_from_removal`).
        // Only that one: each pixel program learned puts every pipeline it is in into a form
        // AMD's driver compiler can take minutes on, and two big pixel programs learned from the
        // commands before a barrier stop held an RX 5700 XT's loading screen for good on a first
        // start (their pipelines never got made).
        if i == done {
            match stopped_program(&marker) {
                Some(Stopped::Records(h)) => STOPPED_RECORDS_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).push(h),
                Some(Stopped::Pixel(h)) => STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).push(h),
                None => {}
            }
        }
    }
    // A list that stopped at a barrier: what its barrier stands before (a
    // driver may write the count of a barrier late, with what follows it).
    if history.get(done).is_some_and(barrier) {
        let next = history[done + 1..].iter().position(barrier).map_or(history.len(), |b| done + 1 + b);
        text.push_str(&format!("; after that barrier, commands {}..{next}:", done + 1));
        for i in (done + 1..next).take(16) {
            let op = history[i];
            if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER {
                let what = markers.iter().find(|(at, _)| *at as usize == i).map_or("", |(_, s)| s.as_str());
                let what: String = what.chars().take(240).collect();
                text.push_str(&format!("; marker {i}: {what}"));
            } else {
                text.push_str(&format!("; command {i} (op {})", op.0));
            }
        }
    }
    // The batched mesh records' notes around the window, whole (their addresses,
    // `crate::draw` `batched_detail`): a batch's clamps follow a barrier that waits for the
    // draws before them by their vertex stage only, so those draws' pixel work can run beside
    // the clamps, and the compute passes after the window read the roots that may be bad.
    let near: Vec<String> = markers
        .iter()
        .filter(|(at, s)| {
            let at = *at as usize;
            at + 24 >= from && at <= to + 24 && !(from..to).contains(&at) && s.starts_with("records ")
        })
        .take(16)
        .map(|(at, s)| format!("note {at}: {}", s.chars().take(8000).collect::<String>()))
        .collect();
    if !near.is_empty() {
        text.push_str(&format!("; batched notes around it: {}", near.join("; ")));
    }
    text
}

/// The pixel programs of the commands lists stopped at, gathered by [`in_flight`] while a
/// device removal is reported.
static STOPPED_PIXEL_PROGRAMS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// The mesh programs run as records (`crate::meshrecords`) of the commands lists stopped at,
/// gathered by [`in_flight`] while a device removal is reported.
static STOPPED_RECORDS_PROGRAMS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// What the learned lists take from the marker of the command a list stopped at ([`stopped_program`]).
#[derive(Debug, PartialEq, Eq)]
enum Stopped {
    /// The pixel program of a draw: `no-live-quads-learned.txt`.
    Pixel(u64),
    /// The mesh program of a pipeline run as records: `records-leave-out-learned.txt`.
    Records(u64),
}

/// The program [`in_flight`] learns from the marker of the command a list stopped at. A
/// pipeline run as records (`[mesh …, pixel …] as records`) gives its mesh program, never its
/// pixel program: its clamps and compute passes run no pixel program, and the stop of a player's
/// RX 5700 at an interior's stencil prepass (`95a773fcf109943d`, 11/12/2026: three removals, the
/// card at the batch's clamp or compute pass each time) had the pixel program learned, which
/// changed nothing: the next run lost the device at the same command. Its mesh program's
/// pipelines are left out at the next start instead, which takes the compute pass and the draw
/// away together, whichever of them faulted. A draw of any other pipeline gives its pixel program.
fn stopped_program(marker: &str) -> Option<Stopped> {
    let hash_after = |key: &str| {
        let at = marker.find(key)? + key.len();
        let hex = marker.get(at..at + 16)?;
        u64::from_str_radix(hex, 16).ok()
    };
    if marker.contains("] as records") {
        return hash_after("[mesh ").map(Stopped::Records);
    }
    hash_after("pixel ").map(Stopped::Pixel)
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// A window of the given client size, owned by its own message thread.
fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("larp-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if alt_enter(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(0);
    }
    // The runtime's mouse and keyboard see our window's messages too (the
    // picture shown in it, not in the title's).
    if dispatch_presenter_message(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(0);
    }
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Callback installed by the runtime (`larp-hle`) to observe and optionally
/// consume Win32 messages delivered to the host presenter window.
pub type WindowMessageHandler = fn(*mut std::ffi::c_void, u32, usize, isize) -> bool;

static ON_PRESENTER_MESSAGE: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

fn decode_presenter_message_handler(raw: *mut ()) -> Option<WindowMessageHandler> {
    if raw.is_null() {
        None
    } else {
        // SAFETY: `ON_PRESENTER_MESSAGE` only stores null or a valid
        // `WindowMessageHandler` function pointer cast to `*mut ()`.
        Some(unsafe { std::mem::transmute::<*mut (), WindowMessageHandler>(raw) })
    }
}

/// Installs (or clears) the presenter window message handler, returning the
/// one installed before.
pub fn on_presenter_message(handler: Option<WindowMessageHandler>) -> Option<WindowMessageHandler> {
    let next = handler.map_or(std::ptr::null_mut(), |f| f as *mut ());
    decode_presenter_message_handler(ON_PRESENTER_MESSAGE.swap(next, Ordering::AcqRel))
}

/// Hands a presenter window message to the registered [`WindowMessageHandler`]:
/// true when it consumed the message.
pub fn dispatch_presenter_message(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    decode_presenter_message_handler(ON_PRESENTER_MESSAGE.load(Ordering::Acquire))
        .is_some_and(|handler| handler(hwnd, message, wparam, lparam))
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), before anything else sees `message`: true if it is Alt+Enter in
/// the window the picture is shown in, which then goes no further. The key
/// switches that window between how it was and a borderless window over
/// its monitor ([`switch_borderless`]). The swap chain is not touched: its
/// buffers keep the title's size and stretch to the window, as they do to
/// a window of any size, so neither the copy into them nor frame
/// generation (made for the picture's size) is told anything.
/// Private message posted from the render thread to switch `hwnd` to
/// borderless fullscreen safely on its own Win32 message-loop thread.
const WM_APP_BORDERLESS: u32 = 0x8000 + 0x4C;

pub fn alt_enter(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    // The startup display mode (`LARP_DISPLAY_MODE`): borderless once, on the window's thread.
    if message == WM_APP_BORDERLESS {
        if WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            switch_borderless(HWND(hwnd));
        }
        return true;
    }
    // The menu's borderless option ([`ask_borderless`]): taken up on the window's own
    // thread, at any message of the window shown in (the option posts one).
    if hwnd as usize != 0 && hwnd as usize == SHOWN_IN.load(Ordering::Acquire) && !SWITCHING.load(Ordering::Relaxed) {
        let asked = BORDERLESS_ASKED.load(Ordering::Relaxed);
        if asked != 0 && (asked == 2) != BORDERLESS_NOW.load(Ordering::Relaxed) {
            switch_borderless(HWND(hwnd));
        }
    }
    if message == WM_ACTIVATE && hwnd as usize == SHOWN_IN.load(Ordering::Acquire) {
        let topmost = WINDOWED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| w.hwnd == hwnd as usize && w.topmost);
        if topmost {
            let active = (wparam & 0xFFFF) != WA_INACTIVE as usize;
            let z_after = if active { HWND_TOPMOST } else { HWND_NOTOPMOST };
            // SAFETY: the shown window on its own thread; Z-order update only.
            unsafe {
                let _ = SetWindowPos(
                    HWND(hwnd),
                    Some(z_after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
        return false;
    }
    // Alt held: bit 29 of the key's flags.
    const ALT: isize = 1 << 29;
    // The key was already down: a repeat.
    const REPEAT: isize = 1 << 30;
    const VK_RETURN: usize = 0x0D;
    let enter = match message {
        WM_SYSKEYDOWN => wparam == VK_RETURN,
        // The character the key makes, which the default procedure would
        // turn into the window menu's key.
        WM_SYSCHAR => wparam == usize::from(b'\r'),
        _ => false,
    };
    if !enter || lparam & ALT == 0 || hwnd as usize != SHOWN_IN.load(Ordering::Acquire) {
        return false;
    }
    if message == WM_SYSKEYDOWN && lparam & REPEAT == 0 {
        switch_borderless(HWND(hwnd));
        // Alt+Enter wins over the menu's choice until the menu changes it again.
        let now = BORDERLESS_NOW.load(Ordering::Relaxed);
        if BORDERLESS_ASKED.load(Ordering::Relaxed) != 0 {
            BORDERLESS_ASKED.store(if now { 2 } else { 1 }, Ordering::Relaxed);
        }
    }
    true
}

/// Whether the window shown in is borderless over its monitor now.
static BORDERLESS_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// What the menu asks: 0 nothing (the window stays as Alt+Enter leaves it), 1 a window
/// with its frame, 2 borderless.
static BORDERLESS_ASKED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// [`switch_borderless`] is running: the messages it sends the window take nothing up.
static SWITCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The menu's borderless option (`None`: its default, the window as it is). Taken up on
/// the window's thread at its next message, which this posts.
pub fn ask_borderless(on: Option<bool>) {
    BORDERLESS_ASKED.store(match on { None => 0, Some(false) => 1, Some(true) => 2 }, Ordering::Relaxed);
    let shown = SHOWN_IN.load(Ordering::Acquire);
    if shown != 0 {
        // SAFETY: a plain post to the window; a window gone makes it fail, nothing else.
        let _ = unsafe { PostMessageW(Some(HWND(shown as *mut _)), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// The menu's line for the borderless option.
pub fn borderless_status() -> String {
    if BORDERLESS_NOW.load(Ordering::Relaxed) { "Borderless over the monitor.".to_owned() } else { "A window with its frame.".to_owned() }
}

/// How a window was before [`switch_borderless`] made it cover its monitor.
struct Windowed {
    hwnd: usize,
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
    topmost: bool,
}

// SAFETY: a window's handle as a number and plain values.
unsafe impl Send for Windowed {}

static WINDOWED: Mutex<Option<Windowed>> = Mutex::new(None);

/// Makes `hwnd` a borderless window over the monitor it is on, or, if it
/// is one, puts back its frame, place and size. On the window's thread.
/// Ends [`SWITCHING`] however [`switch_borderless`] returns.
struct Switched;
impl Drop for Switched {
    fn drop(&mut self) {
        SWITCHING.store(false, Ordering::Relaxed);
    }
}

fn switch_borderless(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    SWITCHING.store(true, Ordering::Relaxed);
    let _done = Switched;
    // Not held while the window is moved: that sends it messages.
    let was = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: our caller's window, on its own thread; plain calls on it.
    unsafe {
        if let Some(was) = was.filter(|w| w.hwnd == hwnd.0 as usize) {
            SetWindowLongPtrW(hwnd, GWL_STYLE, was.style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, was.ex_style);
            let _ = SetWindowPlacement(hwnd, &was.placement);
            // The frame put back is drawn; also drop HWND_TOPMOST if composed borderless set it.
            let (after, flags) = if was.topmost {
                (Some(HWND_NOTOPMOST), SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED)
            } else {
                (None, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED)
            };
            let _ = SetWindowPos(hwnd, after, 0, 0, 0, 0, flags);
            BORDERLESS_NOW.store(false, Ordering::Relaxed);
            tracing::debug!("Alt+Enter: the window is back as it was");
            return;
        }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut placement).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool()
        {
            tracing::warn!("Alt+Enter: the window's place or its monitor is not known; the window stays as it is");
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !edges);
        let m = monitor.rcMonitor;
        // Only trim 1px off borderless height when the swap chain exceeds the monitor's
        // dimensions (or opted in via LARP_NO_TEARING=1 / LARP_BORDERLESS_COMPOSED=1),
        // keeping full monitor height for normal native-resolution / G-SYNC setups
        // (avoids Windows 11 taskbar auto-hide regressions). Opt out with LARP_BORDERLESS_EXACT=1.
        let env_on = |name: &str| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
        };
        let exact = env_on("LARP_BORDERLESS_EXACT");
        let avoid_direct_flip =
            !exact && (OVERSIZED_SWAPCHAIN.load(Ordering::Relaxed) || env_on("LARP_NO_TEARING") || env_on("LARP_BORDERLESS_COMPOSED"));
        // To stay in DWM Composed Flip the window must not match the monitor exactly: it is made
        // 1 px taller than the monitor, not shorter, so that no row of the monitor is left
        // uncovered (1 px shorter showed the taskbar's top row under the picture, on a
        // 3440x1440 monitor with a 3840x2160 swap chain). The extra row is past the monitor.
        let borderless_h = if avoid_direct_flip { (m.bottom - m.top) + 1 } else { m.bottom - m.top };
        // When `borderless_h` differs from the monitor to stay in DWM Composed Flip,
        // Windows Shell may not treat the window as fullscreen and leave the taskbar on top.
        // Promote to HWND_TOPMOST while active (cleared on WM_ACTIVATE WA_INACTIVE for Alt+Tab).
        let z_after = if avoid_direct_flip { HWND_TOPMOST } else { HWND_TOP };
        let _ = SetWindowPos(
            hwnd,
            Some(z_after),
            m.left,
            m.top,
            m.right - m.left,
            borderless_h,
            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Windowed { hwnd: hwnd.0 as usize, style, ex_style, placement, topmost: avoid_direct_flip });
        BORDERLESS_NOW.store(true, Ordering::Relaxed);
        tracing::debug!(
            left = m.left,
            top = m.top,
            width = m.right - m.left,
            height = m.bottom - m.top,
            "Alt+Enter: the window covers its monitor, without a frame"
        );
    }
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("larp");
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("LumeGX"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod card_fetch_trim_tests {
    use super::fetch_idle;

    #[test]
    fn a_fetch_buffer_goes_only_after_its_idle_time() {
        assert!(!fetch_idle(1_000, 10_999, 10_000));
        assert!(fetch_idle(1_000, 11_000, 10_000));
        // A clock that reads before the last use is never idle.
        assert!(!fetch_idle(5_000, 4_000, 2_000));
    }

    #[test]
    fn the_sweeps_lock_is_tried_not_waited_for() {
        let m = std::sync::Mutex::new(0u32);
        let held = m.lock().unwrap();
        assert!(matches!(m.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        drop(held);
        assert!(m.try_lock().is_ok());
    }
}
