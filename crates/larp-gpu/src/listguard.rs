//! With device-removed data on (`crate::host::dred_on`): is an allocator
//! reset only once the card is done with every list recorded from it?
//!
//! Every list sent is noted against the allocator it was last opened on,
//! and the queue's next signal of each fence gives those a fence value that
//! tells they have run. A reset checks that one of them is reached a queue:
//! several threads signal the graphics queue, each a fence of its own, and
//! note it just before, so the order they are noted in need not be the
//! queue's. Held to the first noted alone, lists whose flight had landed
//! were said to be reset early while the landing thread's own signal,
//! noted ahead of the flight's, was yet to be sent. One that comes too early is said in the
//! log at once, whether or not the card faults on it: the fault is rare,
//! the early reset would not be. The removal report adds the allocators
//! made or reset shortly before ([`recent`]).
//!
//! Off, each call is the D3D12 call alone.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

struct Used {
    id: u32,
    made: Instant,
    reset: Option<Instant>,
    resets: u32,
    /// Lists sent from it since its reset.
    sent: u32,
    /// By queue it had lists sent to: the first value of each fence noted
    /// behind the last of them.
    behind: Vec<(usize, Vec<(ID3D12Fence, u64)>)>,
}

#[derive(Default)]
struct Guard {
    /// The allocator (its address) each list (its address) was last opened on.
    lists: HashMap<usize, usize>,
    allocators: HashMap<usize, Used>,
    early: u32,
    checked: u64,
}

// SAFETY: fences are free-threaded; the addresses are only compared.
unsafe impl Send for Guard {}

static GUARD: Mutex<Option<Guard>> = Mutex::new(None);

fn guard() -> MutexGuard<'static, Option<Guard>> {
    let mut guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(Guard::default);
    guard
}

impl Guard {
    fn allocator(&mut self, key: usize) -> &mut Used {
        let id = self.allocators.len() as u32;
        self.allocators.entry(key).or_insert_with(|| Used {
            id,
            made: Instant::now(),
            reset: None,
            resets: 0,
            sent: 0,
            behind: Vec::new(),
        })
    }

    fn sent(&mut self, queue: usize, list: usize) {
        let Some(&key) = self.lists.get(&list) else { return };
        let used = self.allocator(key);
        used.sent += 1;
        match used.behind.iter_mut().find(|(q, _)| *q == queue) {
            // What was signalled so far says nothing of this list.
            Some((_, signals)) => signals.clear(),
            None => used.behind.push((queue, Vec::new())),
        }
    }

    fn signalled(&mut self, queue: usize, fence: &ID3D12Fence, value: u64) {
        for used in self.allocators.values_mut() {
            let Some((_, signals)) = used.behind.iter_mut().find(|(q, _)| *q == queue) else { continue };
            if !signals.iter().any(|(f, _)| f == fence) {
                signals.push((fence.clone(), value));
            }
        }
    }

    /// The allocator is about to be reset: what the card may still run of
    /// it, by `reached` (a fence's value).
    fn reset(&mut self, key: usize, reached: impl Fn(&ID3D12Fence) -> u64) -> Option<String> {
        self.checked += 1;
        let used = self.allocator(key);
        // A queue is done with it once any fence behind its last list is reached.
        let waiting: Vec<Vec<(u64, u64)>> = used
            .behind
            .iter()
            .map(|(_, signals)| signals.iter().map(|(f, v)| (reached(f), *v)).collect::<Vec<_>>())
            .filter(|signals| signals.iter().all(|(at, v)| at < v))
            .collect();
        let early = (!waiting.is_empty()).then(|| {
            format!(
                "allocator {} (reset {} times before), {} lists sent from it: by queue not done with it, fence values \
                 reached and needed {waiting:?}",
                used.id,
                used.resets,
                used.sent,
            )
        });
        used.behind.clear();
        used.sent = 0;
        used.resets += 1;
        used.reset = Some(Instant::now());
        if early.is_some() {
            self.early += 1;
        }
        early
    }
}

/// `list` was opened on `allocator`.
pub(crate) fn opened(list: &ID3D12GraphicsCommandList, allocator: &ID3D12CommandAllocator) {
    if crate::host::dred_on() {
        let mut guard = guard();
        let guard = guard.as_mut().expect("made above");
        let key = allocator.as_raw() as usize;
        let new = !guard.allocators.contains_key(&key);
        let id = guard.allocator(key).id;
        guard.lists.insert(list.as_raw() as usize, key);
        if new {
            // SAFETY: a live object; the name is copied.
            let _ = unsafe { allocator.SetName(&windows::core::HSTRING::from(format!("allocator {id}"))) };
        }
    }
}

/// An allocator is let go: another may get its address.
pub(crate) fn gone(allocator: &ID3D12CommandAllocator) {
    if crate::host::dred_on() {
        guard().as_mut().expect("made above").allocators.remove(&(allocator.as_raw() as usize));
    }
}

/// `ID3D12CommandQueue::ExecuteCommandLists`.
///
/// # Safety
/// As that call's.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    if crate::host::dred_on() {
        // Noted first: a list may be given back as soon as it is sent.
        let mut guard = guard();
        let guard = guard.as_mut().expect("made above");
        for list in lists.iter().flatten() {
            guard.sent(queue.as_raw() as usize, list.as_raw() as usize);
        }
    }
    // (Heaps evicted for a moment are resident again first.)
    let _here = crate::seat::entering();
    // SAFETY: the caller's.
    unsafe { queue.ExecuteCommandLists(lists) }
}

/// `ID3D12CommandQueue::Signal`.
///
/// # Safety
/// As that call's.
pub(crate) unsafe fn signal(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
    if crate::host::dred_on() {
        guard().as_mut().expect("made above").signalled(queue.as_raw() as usize, fence, value);
    }
    // SAFETY: the caller's.
    unsafe { queue.Signal(fence, value) }
}

/// `ID3D12CommandAllocator::Reset`.
///
/// # Safety
/// As that call's.
pub(crate) unsafe fn reset(allocator: &ID3D12CommandAllocator) -> windows::core::Result<()> {
    if crate::host::dred_on() {
        let (early, count) = {
            let mut guard = guard();
            let guard = guard.as_mut().expect("made above");
            // SAFETY: a live fence.
            let early = guard.reset(allocator.as_raw() as usize, |f| unsafe { f.GetCompletedValue() });
            if guard.checked % 200_000 == 0 {
                tracing::info!("command allocators: {} resets checked, {} of them early", guard.checked, guard.early);
            }
            (early, guard.early)
        };
        if let Some(early) = early
            && count <= 40
        {
            tracing::error!("a command allocator is reset while the card may still run its lists: {early}");
        }
    }
    // SAFETY: the caller's.
    unsafe { allocator.Reset() }
}

/// For the removal report: resets checked and early, and the allocators made
/// in the last second or reset in the last 50 ms.
pub(crate) fn recent() -> String {
    if !crate::host::dred_on() {
        return String::new();
    }
    let guard = guard();
    let guard = guard.as_ref().expect("made above");
    let now = Instant::now();
    let ms = |at: Instant| now.duration_since(at).as_secs_f64() * 1000.0;
    let mut made: Vec<_> = guard.allocators.values().filter(|u| ms(u.made) < 1000.0).collect();
    made.sort_by_key(|u| std::cmp::Reverse(u.made));
    let mut reset: Vec<_> = guard.allocators.values().filter_map(|u| Some((ms(u.reset?), u))).filter(|r| r.0 < 50.0).collect();
    reset.sort_by(|a, b| a.0.total_cmp(&b.0));
    format!(
        "; allocators: {} alive, {} resets checked, {} early; made in the last second {:?}; reset in the last 50 ms {:?}",
        guard.allocators.len(),
        guard.checked,
        guard.early,
        made.iter().take(12).map(|u| format!("{} {:.0} ms ago", u.id, ms(u.made))).collect::<Vec<_>>(),
        reset.iter().take(24).map(|(at, u)| format!("{} {at:.1} ms ago", u.id)).collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence() -> ID3D12Fence {
        let host = crate::host::host().expect("a host");
        // SAFETY: plain object creation.
        unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence")
    }

    #[test]
    #[ignore = "needs a D3D12 device"]
    fn an_early_reset_is_told_from_one_in_time() {
        let mut g = Guard::default();
        let f = fence();
        g.lists.insert(1, 100);
        assert_eq!(g.reset(100, |_| 0), None, "nothing sent");
        g.sent(7, 1);
        assert!(g.reset(100, |_| 0).is_some(), "sent, no signal yet");
        g.sent(7, 1);
        g.signalled(8, &f, 3);
        assert!(g.reset(100, |_| 9).is_some(), "another queue's signal does not count");
        g.sent(7, 1);
        g.signalled(7, &f, 3);
        assert!(g.reset(100, |_| 2).is_some(), "the fence is not there yet");
        g.sent(7, 1);
        g.signalled(7, &f, 4);
        assert_eq!(g.reset(100, |_| 4), None, "run");
        assert_eq!((g.checked, g.early), (5, 3));
    }

    #[test]
    #[ignore = "needs a D3D12 device"]
    fn a_reset_is_in_time_once_any_fence_behind_the_lists_is_reached() {
        let mut g = Guard::default();
        let (ours, landing) = (fence(), fence());
        g.lists.insert(1, 100);
        // The landing thread notes its signal between a submission's lists and that
        // submission's own signal, and is slower to send it.
        g.sent(7, 1);
        g.signalled(7, &landing, 883);
        g.signalled(7, &ours, 9);
        assert_eq!(g.reset(100, |f| if *f == ours { 9 } else { 882 }), None, "the card ran the lists");
        // Neither is reached: early.
        g.sent(7, 1);
        g.signalled(7, &landing, 884);
        g.signalled(7, &ours, 10);
        assert!(g.reset(100, |f| if *f == ours { 9 } else { 883 }).is_some());
        // What was signalled ahead of a later list does not count for it.
        g.sent(7, 1);
        g.signalled(7, &ours, 11);
        g.sent(7, 1);
        assert!(g.reset(100, |_| 11).is_some());
        // Each queue for itself.
        g.sent(7, 1);
        g.sent(8, 1);
        g.signalled(7, &ours, 12);
        g.signalled(8, &landing, 885);
        assert!(g.reset(100, |f| if *f == ours { 12 } else { 884 }).is_some());
    }
}
