//! With frame generation and `LARP_FG_PRESENT_QUEUE=1`, the layer's swap chain
//! presents from a queue of its own, and the lists that put a picture into one
//! of its buffers run there.
//!
//! Off unless an on word asks for it: the graphics queue then presents and the
//! buffers are made again with a plain `ResizeBuffers`. It was on by default in
//! 1.0.12, and on some players' PCs the card was lost with it (0x887A002B,
//! access denied), on some at every start within a second of the first present.
//! Which list writes a buffer from the wrong queue there is not known.
//!
//! On the title's graphics queue such a list, and the present behind it, stand
//! in line with the title's next frame: where one of them waits for the
//! screen's refresh, all that the title sent behind it waits too. With two
//! pictures shown to each of the title's frames that made its frames whole
//! refreshes long (33 or 50 ms at 60 Hz, where the same work took 34 to 38
//! without frame generation), and a picture due while the title's lists ran was
//! shown only behind them. Here the wait is this queue's alone.
//!
//! Direct3D lets only lists of a swap chain's own queue write its buffers, so a
//! frame of the title's presented as it is meanwhile (a menu, a loading screen)
//! is drawn into a picture of ours on the graphics queue ([`PresentQueue::staging`])
//! and copied from there on this one ([`PresentQueue::copy_to`]). The buffers go
//! to this queue and back where they are made again for another count
//! ([`resize`]): without frame generation nothing here runs.
//!
//! Nor, though asked for, where another program's `dxgi.dll` beside LumeGX
//! stands before Windows' own (OptiScaler, say; [`crate::uploadheaps::proxy`]).
//! It wraps the swap chain and draws into it, and with OptiScaler the game ended
//! at the first presents after the buffers had gone to another queue.
//!
//! A queue for the presents as in AMD's FidelityFX frame generation swap chain;
//! the picture between the queues for plain presents is from
//! larp-more-better (GPL-3.0-or-later), which has it from AMER.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_FLAG, IDXGISwapChain3};
use windows::core::{IUnknown, Interface, Result};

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

/// Whether the swap chain's buffers are this queue's now.
static OWN: AtomicBool = AtomicBool::new(false);
/// They could not be given to it, or it could not be made: not tried again.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether the value of `LARP_FG_PRESENT_QUEUE` asks for the queue: an on word only.
fn asked_for(value: Option<&std::ffi::OsStr>) -> bool {
    crate::fgcar::opt_in("LARP_FG_PRESENT_QUEUE", value)
}

/// Whether the swap chain's buffers are to be this queue's: where asked for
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

/// The queue, where the swap chain's buffers are its own now.
pub(crate) fn own() -> Option<&'static PresentQueue> {
    if OWN.load(Relaxed) { QUEUE.get().and_then(Option::as_ref) } else { None }
}

/// `ResizeBuffers`, with the buffers given to this queue (`to_own`) or to
/// `graphics`. No buffer is held and no list that names one still runs, on
/// either queue. True: they are this queue's now.
pub(crate) fn resize(
    swap_chain: &IDXGISwapChain3,
    graphics: &ID3D12CommandQueue,
    device: &ID3D12Device,
    to_own: bool,
    (count, [width, height], format, flags): (u32, [u32; 2], DXGI_FORMAT, DXGI_SWAP_CHAIN_FLAG),
) -> Result<bool> {
    let give = |queue: &ID3D12CommandQueue| -> Result<()> {
        let queues = vec![Some(queue.cast::<IUnknown>()?); count as usize];
        let nodes = vec![0u32; count as usize];
        // SAFETY: as many queues and nodes as buffers; the caller's word on the buffers.
        unsafe { swap_chain.ResizeBuffers1(count, width, height, format, flags, nodes.as_ptr(), queues.as_ptr()) }
    };
    if to_own {
        let made = QUEUE.get_or_init(|| {
            PresentQueue::new(device, graphics)
                .inspect_err(|e| tracing::warn!(error = %e, "frame generation: no queue of its own for the presents"))
                .ok()
        });
        match made.as_ref().map(|own| give(&own.queue)) {
            Some(Ok(())) => {
                if !OWN.swap(true, Relaxed) {
                    tracing::info!("frame generation: the swap chain presents from a queue of its own (LARP_FG_PRESENT_QUEUE)");
                }
                return Ok(true);
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "frame generation: the swap chain does not take a queue of its own; it presents from the graphics queue");
            }
            None => {}
        }
        REFUSED.store(true, Relaxed);
    }
    if OWN.load(Relaxed) {
        give(graphics)?;
        OWN.store(false, Relaxed);
        if let Some(Some(own)) = QUEUE.get() {
            // (Every list of it has run.)
            let mut plain = held(&own.plain);
            plain.staging = None;
            plain.lists.clear();
        }
        return Ok(false);
    }
    // SAFETY: the caller's word on the buffers.
    unsafe { swap_chain.ResizeBuffers(count, width, height, format, flags) }?;
    Ok(false)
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
        let start = std::time::Instant::now();
        // SAFETY: our fence. (A removed device reads as reached: the resize then fails and says so.)
        while unsafe { self.fence.GetCompletedValue() } < value {
            if start.elapsed() > most {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        true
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
