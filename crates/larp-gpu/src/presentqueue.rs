//! With frame generation and `LARP_FG_PRESENT_QUEUE=1`, the layer's swap chain
//! presents from a queue of its own, and the lists that put a picture into one
//! of its buffers run there.
//!
//! Off unless an on word asks for it: the graphics queue then presents. It was
//! on by default in 1.0.12, and on some players' PCs the card was lost with it
//! (0x887A002B, access denied), on some at every start within a second of the
//! first present. The swap chain was then made on the graphics queue and its
//! buffers moved to this one (`ResizeBuffers1`). Direct3D lets no other queue
//! write them from there on, and takes the card for one list that does
//! (`foreign_tests`); no list of ours does. A program that draws over the
//! picture (a mod's menu, an overlay) and keeps the queue it saw at the swap
//! chain's making sends just such a list. So a swap chain now has one queue for
//! its whole life: it is made on this one where frame generation is on by then
//! ([`for_making`]); turned on later, a new swap chain takes the place of the
//! old ([`remake`]), once, and it stays when frame generation goes off. A program
//! that keeps the first queue it ever saw lists on, whatever the swap chain,
//! still loses the card.
//!
//! On the title's graphics queue such a list, and the present behind it, stand
//! in line with the title's next frame: where one of them waits for the
//! screen's refresh, all that the title sent behind it waits too. With two
//! pictures shown to each of the title's frames that made its frames whole
//! refreshes long (33 or 50 ms at 60 Hz, where the same work took 34 to 38
//! without frame generation), and a picture due while the title's lists ran was
//! shown only behind them. Here the wait is this queue's alone.
//!
//! A frame of the title's presented as it is (a menu, a loading screen, all of
//! them once frame generation is off again) is drawn into a picture of ours on
//! the graphics queue ([`PresentQueue::staging`]) and copied from there on this
//! one ([`PresentQueue::copy_to`]): one copy of the picture more. Where frame
//! generation was never on nothing here runs.
//!
//! Nor, though asked for, does it where another program's `dxgi.dll` beside LumeGX
//! stands before Windows' own (OptiScaler, say; [`crate::uploadheaps::proxy`]).
//! It wraps the swap chain and draws into it, and with OptiScaler the game ended
//! at the first presents after the buffers had gone to another queue. (Not tried
//! with a swap chain made on this queue.)
//!
//! A queue for the presents as in AMD's FidelityFX frame generation swap chain;
//! the picture between the queues for plain presents is from
//! larp-more-better (GPL-3.0-or-later), which has it from AMER.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory2, IDXGISwapChain3};
use windows::core::{Interface, Result};

use crate::host::transition;

pub(crate) struct PresentQueue {
    device: ID3D12Device,
    graphics: ID3D12CommandQueue,
    queue: ID3D12CommandQueue,
    /// Signalled here behind every list.
    pub(crate) fence: ID3D12Fence,
    /// The value last signalled on it.
    sent: Mutex<u64>,
    /// Signalled here behind the last list that reads a frame's pictures.
    free: ID3D12Fence,
    /// The value last given out for it.
    taken: AtomicU64,
    /// Signalled on the graphics queue behind the staging picture's lists.
    drawn: ID3D12Fence,
    plain: Mutex<Plain>,
}

// SAFETY: D3D12 objects, which are free-threaded, and locks.
unsafe impl Send for PresentQueue {}
// SAFETY: as above.
unsafe impl Sync for PresentQueue {}

/// What the title's own presents go through.
#[derive(Default)]
struct Plain {
    /// The picture, with the width, height and format it was made for.
    staging: Option<(ID3D12Resource, (u64, u32, i32))>,
    /// The value last signalled on [`PresentQueue::drawn`].
    drawn: u64,
    /// Lists, each with the value of [`PresentQueue::fence`] behind its last run.
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the swap chain was made on this queue.
static OWN: AtomicBool = AtomicBool::new(false);
/// No swap chain could be made on it, or it could not be made: not tried again.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether the value of `LARP_FG_PRESENT_QUEUE` asks for the queue: an on word only.
fn asked_for(value: Option<&std::ffi::OsStr>) -> bool {
    crate::fgcar::opt_in("LARP_FG_PRESENT_QUEUE", value)
}

/// Whether the swap chain is to be this queue's: where asked for
/// ([`asked_for`]), with frame generation of the layer's own on a swap chain of
/// its own (Intel's and AMD's have queues of theirs). Not under Wine, whose swap chain keeps the queue it
/// was made on whatever it is told, and not behind another program's `dxgi.dll`.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !asked_for(std::env::var_os("LARP_FG_PRESENT_QUEUE").as_deref()) || crate::host::on_wine() {
            return false;
        }
        let Some(proxy) = crate::uploadheaps::proxy() else { return true };
        tracing::info!(
            "frame generation: the pictures are presented from the game's own queue in spite of LARP_FG_PRESENT_QUEUE, as a {proxy} beside LumeGX is \
             loaded (another program's, such as OptiScaler): with a queue of their own the game ended at the first ones"
        );
        false
    }) && !REFUSED.load(Relaxed)
        && !crate::xefg::presents()
        && !crate::fsrfg::proxy()
        && crate::dlssfg::pictures_a_present() > 1
}

static QUEUE: OnceLock<Option<PresentQueue>> = OnceLock::new();

/// The queue, where the swap chain is its own.
pub(crate) fn own() -> Option<&'static PresentQueue> {
    if OWN.load(Relaxed) { QUEUE.get().and_then(Option::as_ref) } else { None }
}

fn made(device: &ID3D12Device, graphics: &ID3D12CommandQueue) -> Option<&'static PresentQueue> {
    let queue = QUEUE.get_or_init(|| {
        PresentQueue::new(device, graphics)
            .inspect_err(|e| tracing::warn!(error = %e, "frame generation: no queue of its own for the presents"))
            .ok()
    });
    if queue.is_none() {
        REFUSED.store(true, Relaxed);
    }
    queue.as_ref()
}

fn is_own() {
    OWN.store(true, Relaxed);
    tracing::info!("frame generation: the swap chain presents from a queue of its own (LARP_FG_PRESENT_QUEUE)");
}

fn refused(why: std::fmt::Arguments) {
    REFUSED.store(true, Relaxed);
    tracing::warn!("frame generation: no swap chain on a queue of its own; it presents from the graphics queue: {why}");
}

/// The swap chain `make` makes on the queue it is given: this one where it is
/// wanted by now ([`wanted`]), else `graphics`, as where it cannot be made here.
pub(crate) fn for_making(
    device: &ID3D12Device,
    graphics: &ID3D12CommandQueue,
    make: impl Fn(&ID3D12CommandQueue) -> Result<IDXGISwapChain3>,
) -> Result<IDXGISwapChain3> {
    // (One made anew after a failure: the last one's queue says nothing of it.)
    OWN.store(false, Relaxed);
    if wanted()
        && let Some(own) = made(device, graphics)
    {
        match make(&own.queue) {
            Ok(swap_chain) => {
                is_own();
                return Ok(swap_chain);
            }
            Err(e) => refused(format_args!("{e}")),
        }
    }
    make(graphics)
}

/// The references to `swap_chain`, this one among them.
fn references(swap_chain: &IDXGISwapChain3) -> u32 {
    let raw = swap_chain.as_raw();
    // SAFETY: a live object; the reference taken is given back.
    unsafe {
        let vtable = *raw.cast::<*const windows::core::IUnknown_Vtbl>();
        ((*vtable).AddRef)(raw);
        ((*vtable).Release)(raw)
    }
}

/// A swap chain on this queue in place of `swap_chain`, one on `graphics` with the
/// same description for the same window. Windows makes a window's next one only when the
/// last is gone, so nothing may hold it but the caller: where another program
/// does, it is given back as it is, and the queue not asked for again. No buffer is
/// held, and `ResizeBuffers` was just called, at which such a program lets go of
/// its own. `Err`: the window has none now; the caller makes one.
pub(crate) fn remake(
    swap_chain: IDXGISwapChain3,
    graphics: &ID3D12CommandQueue,
    device: &ID3D12Device,
) -> Result<IDXGISwapChain3> {
    let Some(own) = made(device, graphics) else { return Ok(swap_chain) };
    // (The presents behind the last lists too.)
    if !own.graphics_drained(std::time::Duration::from_secs(2)) {
        refused(format_args!("the card is too far behind"));
        return Ok(swap_chain);
    }
    let held_by = references(&swap_chain);
    if held_by != 1 {
        refused(format_args!("another program holds the one there is ({} references)", held_by - 1));
        return Ok(swap_chain);
    }
    // SAFETY: plain queries and creations; the queues are ours.
    unsafe {
        let (desc, hwnd) = (swap_chain.GetDesc1()?, swap_chain.GetHwnd()?);
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        drop(swap_chain);
        let make = |queue: &ID3D12CommandQueue| {
            factory.CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()
        };
        match make(&own.queue) {
            Ok(new) => {
                is_own();
                Ok(new)
            }
            Err(e) => {
                refused(format_args!("{e}"));
                make(graphics)
            }
        }
    }
}

/// Whether `fence` comes to `value` within `most`.
fn reached(fence: &ID3D12Fence, value: u64, most: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    // SAFETY: our fence. (A removed device reads as reached: what comes next then fails and says so.)
    while unsafe { fence.GetCompletedValue() } < value {
        if start.elapsed() > most {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    true
}

impl PresentQueue {
    pub(crate) fn new(device: &ID3D12Device, graphics: &ID3D12CommandQueue) -> Result<PresentQueue> {
        // SAFETY: plain object creation.
        unsafe {
            Ok(PresentQueue {
                // Before the title's lists where both have some: a picture's list is short.
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                })?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                drawn: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                sent: Mutex::new(0),
                free: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                taken: AtomicU64::new(0),
                plain: Mutex::default(),
                device: device.clone(),
                graphics: graphics.clone(),
            })
        }
    }

    /// Runs `list` here once `after`, a value signalled on another queue, is
    /// reached; the value of [`PresentQueue::fence`] behind it.
    pub(crate) fn run(&self, list: &ID3D12GraphicsCommandList, (fence, value): (&ID3D12Fence, u64)) -> Result<u64> {
        let list: ID3D12CommandList = list.cast()?;
        let mut sent = held(&self.sent);
        // SAFETY: a closed list of ours, our queue and fences.
        unsafe {
            if fence.GetCompletedValue() < value {
                self.queue.Wait(fence, value)?;
            }
            crate::listguard::execute(&self.queue, &[Some(list)]);
            crate::listguard::signal(&self.queue, &self.fence, *sent + 1)?;
        }
        *sent += 1;
        Ok(*sent)
    }

    /// The graphics queue runs nothing sent from here on before this one has run
    /// what is behind `value`. Whether it had to be told.
    pub(crate) fn graphics_after(&self, value: u64) -> Result<bool> {
        self.graphics_after_of(&self.fence, value)
    }

    fn graphics_after_of(&self, fence: &ID3D12Fence, value: u64) -> Result<bool> {
        // SAFETY: our queue and fences.
        unsafe {
            if fence.GetCompletedValue() >= value {
                return Ok(false);
            }
            self.graphics.Wait(fence, value)?;
        }
        Ok(true)
    }

    /// A value for a frame whose pictures are to be shown from here. It has to be
    /// given back, in the order of the frames.
    pub(crate) fn take(&self) -> u64 {
        self.taken.fetch_add(1, Relaxed) + 1
    }

    /// No list sent from here on reads the pictures of the frame with this value.
    pub(crate) fn give_back(&self, value: u64) {
        if value == 0 {
            return;
        }
        // SAFETY: our queue and fence. (It fails on a removed device, whose fences
        // read as reached.)
        let _ = unsafe { crate::listguard::signal(&self.queue, &self.free, value) };
    }

    /// The graphics queue runs nothing sent from here on before the pictures of the
    /// frame with this value have been read for the last time. They may still have
    /// to be given back: the list that reads them waits for nothing sent after this.
    pub(crate) fn graphics_after_given_back(&self, value: u64) -> Result<bool> {
        self.graphics_after_of(&self.free, value)
    }

    /// Whether every list has run within `most`; one more signal says so for the
    /// presents behind them too.
    pub(crate) fn drained(&self, most: std::time::Duration) -> bool {
        let value = {
            let mut sent = held(&self.sent);
            // SAFETY: our queue and fence.
            if unsafe { crate::listguard::signal(&self.queue, &self.fence, *sent + 1) }.is_err() {
                return false;
            }
            *sent += 1;
            *sent
        };
        reached(&self.fence, value, most)
    }

    /// Whether the graphics queue has run all sent to it so far within `most`.
    fn graphics_drained(&self, most: std::time::Duration) -> bool {
        let value = {
            let mut plain = held(&self.plain);
            // SAFETY: our queue and fence.
            if unsafe { crate::listguard::signal(&self.graphics, &self.drawn, plain.drawn + 1) }.is_err() {
                return false;
            }
            plain.drawn += 1;
            plain.drawn
        };
        reached(&self.drawn, value, most)
    }

    /// The picture the title's own present is drawn into in place of `buffer`,
    /// in a buffer's state of rest. The graphics queue is told to wait for the
    /// copy made of the one before.
    pub(crate) fn staging(&self, buffer: &ID3D12Resource) -> Option<ID3D12Resource> {
        let last = *held(&self.sent);
        self.graphics_after(last).ok()?;
        // SAFETY: a live buffer.
        let desc = unsafe { buffer.GetDesc() };
        let key = (desc.Width, desc.Height, desc.Format.0);
        let mut plain = held(&self.plain);
        if plain.staging.as_ref().is_none_or(|(_, made_for)| *made_for != key) {
            let desc = D3D12_RESOURCE_DESC { Alignment: 0, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..desc };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture.
            unsafe {
                self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_PRESENT, None, &mut made)
            }
            .inspect_err(|e| tracing::warn!(error = %e, "present: no picture between the queues"))
            .ok()?;
            let made = made?;
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
            // (Another size comes with a resize, before which all lists have run.)
            plain.staging = Some((made, key));
        }
        plain.staging.as_ref().map(|(staging, _)| staging.clone())
    }

    /// Copies the [`staging`](Self::staging) picture, whose list was just sent to
    /// the graphics queue, into `buffer`, which is presented next.
    pub(crate) fn copy_to(&self, buffer: &ID3D12Resource) -> Result<()> {
        let mut plain = held(&self.plain);
        let Some(staging) = plain.staging.as_ref().map(|(staging, _)| staging.clone()) else { return Ok(()) };
        // SAFETY: our objects; a list is used again once its last run has finished.
        unsafe {
            crate::listguard::signal(&self.graphics, &self.drawn, plain.drawn + 1)?;
            plain.drawn += 1;
            let done = self.fence.GetCompletedValue();
            let index = match plain.lists.iter().position(|l| l.2 <= done) {
                Some(i) => i,
                None => {
                    let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList =
                        self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                    list.Close()?;
                    plain.lists.push((allocator, list, 0));
                    plain.lists.len() - 1
                }
            };
            let after = plain.drawn;
            let (allocator, list, flown) = &mut plain.lists[index];
            allocator.Reset()?;
            list.Reset(&*allocator, None)?;
            list.ResourceBarrier(&[
                transition(&staging, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(buffer, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.CopyResource(buffer, &staging);
            list.ResourceBarrier(&[
                transition(&staging, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
            ]);
            list.Close()?;
            *flown = self.run(list, (&self.drawn, after))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::asked_for;
    use std::ffi::OsStr;

    #[test]
    fn only_an_on_word_asks_for_the_queue() {
        let asked = |value: &str| asked_for(Some(OsStr::new(value)));
        assert!(!asked_for(None), "the default");
        for value in ["1", "on", "true", "yes", "ON", " 1 ", "\"1\""] {
            assert!(asked(value), "{value:?}");
        }
        for value in ["", "0", "off", "false", "no", "2", "queue"] {
            assert!(!asked(value), "{value:?}");
        }
    }
}

/// What Direct3D does with a swap chain whose buffers another queue writes too, as
/// a mod's menu or an overlay does that keeps the first queue it saw. Each case in a
/// process of its own: the card is lost for one where it is refused.
#[cfg(test)]
mod foreign_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;

    const CASE: &str = "LARP_TEST_FOREIGN";
    const SIZE: (u32, u32) = (1280, 720);

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Draws {
        Nothing,
        /// Into the current buffer, behind our list.
        Current,
        /// Into the buffer after it, which is not to be presented now.
        Other,
        /// It only reads the current buffer.
        Reads,
        /// Nobody else, but our list leaves the buffer a render target at the present.
        Unrested,
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Chain {
        /// Made on the graphics queue and left there.
        Graphics,
        /// Its buffers then moved to a queue of its own, as in 1.0.12.
        Moved,
        /// The same, while the graphics queue still has lists and presents of its buffers to run.
        MovedBusy,
        /// Made on its own queue.
        Own,
        /// Made on the graphics queue, and a new one on its own by [`remake`].
        Remade,
        /// The same, while the other program holds the old one.
        Held,
    }
    use Chain::*;

    const LOST: i32 = DXGI_ERROR_ACCESS_DENIED.0;

    /// The case's name; the swap chain; what draws besides us; that on the graphics
    /// queue (else on ours); whether the card is lost.
    const CASES: [(&str, Chain, Draws, bool, bool); 15] = [
        ("graphics queue, overlay on it", Graphics, Draws::Current, true, false),
        ("graphics queue, another buffer on it", Graphics, Draws::Other, true, true),
        ("moved, nobody else", Moved, Draws::Nothing, false, false),
        ("moved while the graphics queue is busy", MovedBusy, Draws::Nothing, false, false),
        ("moved, buffers presented as render targets", Moved, Draws::Unrested, false, false),
        ("moved, overlay on the graphics queue", Moved, Draws::Current, true, true),
        ("moved, overlay reads on the graphics queue", Moved, Draws::Reads, true, false),
        ("moved, overlay on the new queue", Moved, Draws::Current, false, false),
        ("moved, another buffer on the new queue", Moved, Draws::Other, false, true),
        ("made on its own, nobody else", Own, Draws::Nothing, false, false),
        ("made on its own, overlay on it", Own, Draws::Current, false, false),
        ("made on its own, overlay on the graphics queue", Own, Draws::Current, true, true),
        ("made again on its own, overlay on it", Remade, Draws::Current, false, false),
        ("made again on its own, overlay on the graphics queue", Remade, Draws::Current, true, true),
        ("held by another, overlay on the graphics queue", Held, Draws::Current, true, false),
    ];

    /// How many presents went well, and why the device was lost, if it was.
    fn play((_, chain_of, draws, on_graphics, _): (&str, Chain, Draws, bool, bool)) -> (u32, Option<i32>) {
        let hwnd = crate::host::test_window();
        // SAFETY: plain creations, and lists of ours that have finished before they are used again.
        unsafe {
            let device = crate::host::create_host_device().expect("a device");
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let graphics: ID3D12CommandQueue = device.CreateCommandQueue(&desc).expect("a queue");
            let own = made(&device, &graphics).expect("a queue of its own");
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a factory");
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: SIZE.0,
                Height: SIZE.1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let on = if chain_of == Own { &own.queue } else { &graphics };
            let mut chain: IDXGISwapChain3 =
                factory.CreateSwapChainForHwnd(on, hwnd, &desc, None, None).expect("a swap chain").cast().unwrap();
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
                .expect("a heap");
            let target = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr
                    + i * device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize,
            };
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            let mut value = 0;
            // A list that clears (or copies from) `buffer`, run on `queue` behind the one before it and waited for
            // (`Other`: 20,000 times, and not waited for).
            let mut sent = Vec::new();
            let mut run = |queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, which: usize, how: Draws| {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                let mut into: Option<ID3D12Resource> = None;
                if how == Draws::Reads {
                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                    let desc = D3D12_RESOURCE_DESC { Alignment: 0, Flags: D3D12_RESOURCE_FLAG_NONE, ..buffer.GetDesc() };
                    let state = D3D12_RESOURCE_STATE_COPY_DEST;
                    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut into)?;
                    list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.CopyResource(into.as_ref().unwrap(), buffer);
                    list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)]);
                } else {
                    device.CreateRenderTargetView(buffer, None, target(which));
                    list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    for i in 0..if how == Draws::Other { 20_000 } else { 1 } {
                        list.ClearRenderTargetView(target(which), &[0.2, 0.4 * which as f32, i as f32 / 2e4, 1.0], None);
                    }
                    if how != Draws::Unrested {
                        list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
                    }
                }
                list.Close()?;
                queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                value += 1;
                queue.Signal(&fence, value)?;
                while how != Draws::Other && fence.GetCompletedValue() < value {
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
                sent.push((allocator, list, into));
                device.GetDeviceRemovedReason()
            };
            match chain_of {
                Graphics | Own => {}
                Moved | MovedBusy => {
                    if chain_of == MovedBusy {
                        for _ in 0..3 {
                            let buffer = chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap();
                            run(&graphics, &buffer, 0, Draws::Other).unwrap();
                            chain.Present(0, DXGI_PRESENT(0)).unwrap();
                        }
                        println!("behind at the move: {}", own.graphics_drained(std::time::Duration::ZERO).then_some("no").unwrap_or("yes"));
                    }
                    let queues = vec![Some(own.queue.cast::<windows::core::IUnknown>().unwrap()); 3];
                    let nodes = [0u32; 3];
                    chain
                        .ResizeBuffers1(3, SIZE.0, SIZE.1, desc.Format, DXGI_SWAP_CHAIN_FLAG(0), nodes.as_ptr(), queues.as_ptr())
                        .expect("moved");
                }
                Remade | Held => {
                    // Some presents on the first one, as before frame generation is turned on.
                    for _ in 0..10 {
                        run(&graphics, &chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap(), 0, Draws::Current).unwrap();
                        chain.Present(0, DXGI_PRESENT(0)).unwrap();
                    }
                    chain.ResizeBuffers(3, SIZE.0, SIZE.1, desc.Format, DXGI_SWAP_CHAIN_FLAG(0)).expect("resized");
                    let holds = (chain_of == Held).then(|| chain.clone());
                    chain = remake(chain, &graphics, &device).expect("a swap chain");
                    assert_eq!(super::own().is_some(), holds.is_none());
                    assert_eq!(REFUSED.load(Relaxed), holds.is_some());
                }
            }
            let ours = if matches!(chain_of, Graphics | Held) { &graphics } else { &own.queue };
            let mut went = 0;
            let result = (|| -> Result<()> {
                for _ in 0..180 {
                    let index = chain.GetCurrentBackBufferIndex();
                    let buffer: ID3D12Resource = chain.GetBuffer(index)?;
                    run(ours, &buffer, 0, if draws == Draws::Unrested { draws } else { Draws::Current })?;
                    let theirs = if on_graphics { &graphics } else { ours };
                    match draws {
                        Draws::Nothing | Draws::Unrested => {}
                        Draws::Current => run(theirs, &buffer, 1, draws)?,
                        Draws::Reads => run(theirs, &buffer, 1, draws)?,
                        Draws::Other => run(theirs, &chain.GetBuffer((index + 1) % 3)?, 1, Draws::Current)?,
                    }
                    chain.Present(0, DXGI_PRESENT(0)).ok()?;
                    device.GetDeviceRemovedReason()?;
                    went += 1;
                }
                Ok(())
            })();
            let why = device.GetDeviceRemovedReason().err().or(result.err()).map(|e| e.code().0);
            crate::host::close_test_window(hwnd);
            (went, why)
        }
    }

    #[test]
    #[ignore = "needs a card and a desktop (small windows for some seconds)"]
    fn who_may_write_a_buffer() {
        if let Some(case) = std::env::var(CASE).ok().and_then(|v| v.parse::<usize>().ok()) {
            let (went, why) = play(CASES[case]);
            println!("CASE {went} {:#010x}", why.unwrap_or(0));
            return;
        }
        let mut wrong = Vec::new();
        for (i, case) in CASES.iter().enumerate() {
            let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
                .args(["presentqueue::foreign_tests::who_may_write_a_buffer", "--exact", "--ignored", "--nocapture"])
                .env(CASE, i.to_string())
                .output()
                .expect("the case's process");
            let text = String::from_utf8_lossy(&out.stdout);
            let said = text.lines().find_map(|l| l.split_once("CASE ").map(|(_, s)| s.to_owned()));
            println!("{:<55} {}", case.0, said.as_deref().unwrap_or("no answer"));
            // (Lost at the first present, where it is.)
            let right = if case.4 { format!("0 {LOST:#010x}") } else { "180 0x00000000".to_owned() };
            if said.as_deref() != Some(&right) {
                wrong.push((case.0, said, out.status, String::from_utf8_lossy(&out.stderr).into_owned()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The title's presents ([`crate::host::Host::present`]) with frame generation turned
    /// on in play, or on from the start, then off, and the window's picture made
    /// larger: on which queue the swap chain is, and that the card stays.
    #[test]
    #[ignore = "needs a card and a desktop (a window for some seconds)"]
    fn the_titles_presents_as_frame_generation_goes_on_and_off() {
        let Some(from_the_start) = std::env::var(CASE).ok().map(|v| v == "start") else {
            for case in ["start", "play"] {
                let status = std::process::Command::new(std::env::current_exe().expect("the test binary"))
                    .args(["presentqueue::foreign_tests::the_titles_presents_as_frame_generation_goes_on_and_off"])
                    .args(["--exact", "--ignored", "--nocapture"])
                    .env(CASE, case)
                    .env("LARP_FG_PRESENT_QUEUE", "1")
                    .status()
                    .expect("the case's process");
                assert!(status.success(), "on from {case}: {status}");
            }
            return;
        };
        let host = crate::host::host().expect("a host");
        let picture = |width: u32, height: u32| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture.
            unsafe {
                host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
            }
            .expect("a picture");
            crate::resource::HostTexture::for_test(made.unwrap())
        };
        let (small, large) = (picture(1280, 720), picture(1920, 1080));
        crate::dlssfg::offer_for_test();
        let mut frame = 0;
        let mut presents = |shown: &crate::resource::HostTexture, own: bool| {
            for _ in 0..30 {
                frame += 1;
                assert!(host.present(shown, &[], frame).is_some(), "present {frame}");
                assert_eq!(super::own().is_some(), own, "present {frame}");
                // SAFETY: a plain query.
                unsafe { host.device.GetDeviceRemovedReason() }.unwrap_or_else(|e| panic!("present {frame}: {e}"));
            }
        };
        if !from_the_start {
            presents(&small, false);
        }
        assert_eq!(crate::dlssfg::ask(1), 1);
        presents(&small, true);
        assert_eq!(crate::dlssfg::ask(0), 0);
        presents(&small, true);
        presents(&large, true);
        assert_eq!(crate::dlssfg::ask(1), 1);
        presents(&large, true);
        assert!(!REFUSED.load(Relaxed));
    }
}
