//! The words of the host lists' indirect-work budgets (`HostList::budget`):
//! 48 bytes on the card and as many in memory the CPU maps, for each list
//! that clamps indirect work, some hundreds of them.
//!
//! Each was a committed buffer of its own, which the driver gives 256 KiB: a
//! hundred megabytes and more on the card for a few KB, and a second one in
//! the PC's memory.
//!
//! **On the card** each is a buffer of its own still, 64 KiB, the least D3D12
//! places, in heaps of this module's alone. Its list moves it through its
//! states by barriers that name the whole resource, on either host queue, so
//! two lists cannot share one. The heaps are not `crate::heaps`': these
//! buffers live as long as their list, which is kept for the run, and one in
//! each of those heaps would keep it from going back.
//!
//! **In mapped memory** they are places of one buffer: no list names it in a
//! barrier. It is promoted from the common state, to a copy's destination by
//! the lists with words on the card and to unordered access by those without;
//! the two kinds have buffers of their own ([`mapped`]), so that no
//! submission asks one buffer for both.
//!
//! A list gives its place back when it is dropped, which is once the card is
//! done with it, as its buffers were let go then. Places go to the next list
//! that asks; their memory stays, at the most there were at once. What a
//! place held before is not looked at: the list zeroes its words in each
//! recording before the first clamp.

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

use crate::hostmem::Pool;

/// A buffer's bytes on the card and the heap they are cut from: 64 lists'.
const PLACED: u64 = 64 << 10;
const HEAP: u64 = 4 << 20;
/// A list's place in mapped memory, and the buffer they are cut from: 256
/// lists'.
const PLACE: u64 = 256;
const MAPPED: u64 = 64 << 10;

/// Places no list holds.
pub(crate) struct Places<T>(Mutex<Vec<T>>);

/// A place a list holds; given back when dropped.
pub(crate) struct Held<T: 'static> {
    place: Option<T>,
    from: &'static Places<T>,
}

impl<T> std::ops::Deref for Held<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.place.as_ref().expect("held until dropped")
    }
}

impl<T> Drop for Held<T> {
    fn drop(&mut self) {
        self.from.lock().extend(self.place.take());
    }
}

impl<T> Places<T> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<T>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A free place, or one of those `more` makes (with no lock held: a
    /// driver call). None if it makes none.
    fn take(&'static self, more: impl FnOnce() -> Vec<T>) -> Option<Held<T>> {
        let free = self.lock().pop();
        let place = match free {
            Some(place) => place,
            None => {
                let mut made = more();
                let place = made.pop()?;
                self.lock().append(&mut made);
                place
            }
        };
        Some(Held { place: Some(place), from: self })
    }
}

/// A place in a mapped buffer.
pub(crate) struct Words {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    /// Its first byte for the CPU.
    pub(crate) data: usize,
}

static CARD: Places<ID3D12Resource> = Places::new();
/// Of lists with words on the card, and without.
static WORDS: [Places<Words>; 2] = [Places::new(), Places::new()];

/// A buffer on the card for a list's words, in the common state; not zeroed.
pub(crate) fn on_card() -> Option<Held<ID3D12Resource>> {
    CARD.take(|| {
        let Some(host) = crate::host::host() else { return Vec::new() };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: HEAP,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?made.err(), "indirect budgets: no heap on the card; lists that asked count in mapped memory, slower (said once)");
            });
            return Vec::new();
        };
        crate::made::at("heap of indirect budgets", HEAP);
        crate::hostmem::heap(Pool::Bind, &heap);
        crate::host::name(&heap, || "indirect budgets".to_owned());
        let places = (0..HEAP / PLACED)
            .filter_map(|i| host.uav_buffer_from(&heap, i * PLACED, PLACED))
            .inspect(|b| crate::host::name(b, || "indirect budget".to_owned()))
            .collect();
        // Kept for the run: a placed buffer does not hold its heap.
        std::mem::forget(heap);
        places
    })
}

/// A place in mapped memory, for a list with words on the card (`copied`) or
/// without; zeroed when its buffer was made.
pub(crate) fn mapped(copied: bool) -> Option<Held<Words>> {
    WORDS[usize::from(!copied)].take(|| {
        let Some((buffer, data)) = crate::host::host().and_then(|h| h.shared_buffer(Pool::Bind, MAPPED)) else {
            return Vec::new();
        };
        crate::host::name(&buffer, || "indirect budgets, mapped".to_owned());
        (0..MAPPED / PLACE)
            .map(|i| Words { buffer: buffer.clone(), offset: i * PLACE, data: data as usize + (i * PLACE) as usize })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::Places;

    #[test]
    fn a_place_is_one_lists_until_it_is_dropped() {
        static PLACES: Places<u32> = Places::new();
        let a = PLACES.take(|| vec![1, 2, 3]).unwrap();
        let b = PLACES.take(|| unreachable!()).unwrap();
        let c = PLACES.take(|| unreachable!()).unwrap();
        let mut held = [*a, *b, *c];
        held.sort_unstable();
        assert_eq!(held, [1, 2, 3]);
        // None left: more are made, or none are had.
        assert!(PLACES.take(Vec::new).is_none());
        let was = *b;
        drop(b);
        assert_eq!(*PLACES.take(|| unreachable!()).unwrap(), was);
        let more: Vec<_> = (0..3).map(|_| PLACES.take(|| vec![4, 5]).unwrap()).collect();
        let mut all: Vec<u32> = more.iter().map(|p| **p).chain([*a, *c]).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 5);
    }

    /// On the device: places apart in one buffer, zeroed; buffers on the card
    /// apart in one heap.
    #[test]
    #[ignore = "makes a device"]
    fn places_on_the_device_lie_apart() {
        let words: Vec<_> = (0..300).map(|_| super::mapped(false).unwrap()).collect();
        // SAFETY: live buffers.
        let mut at: Vec<u64> = words.iter().map(|w| unsafe { w.buffer.GetGPUVirtualAddress() } + w.offset).collect();
        at.sort_unstable();
        assert!(at.windows(2).all(|p| p[1] - p[0] >= super::PLACE));
        // SAFETY: a mapped place's words, which nothing else writes.
        assert!(words.iter().all(|w| (0..64).all(|k| unsafe { (w.data as *const u32).add(k).read_volatile() } == 0)));
        let card: Vec<_> = (0..70).map(|_| super::on_card().unwrap()).collect();
        // SAFETY: live buffers.
        let mut at: Vec<u64> = card.iter().map(|b| unsafe { b.GetGPUVirtualAddress() }).collect();
        at.sort_unstable();
        assert!(at.windows(2).all(|p| p[1] - p[0] >= super::PLACED));
    }

    /// On the card: two lists that zero their words there and copy them out
    /// at their close write 48 bytes at their own places alone.
    #[test]
    #[ignore = "makes a device"]
    fn lists_copy_their_words_to_their_own_places() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::Interface;
        let host = crate::host::host().unwrap();
        // Places marked, then free again: the lists take from them.
        let marked: Vec<_> = (0..super::MAPPED / super::PLACE).map(|_| super::mapped(true).unwrap()).collect();
        let at: Vec<usize> = marked.iter().map(|w| w.data).collect();
        // SAFETY: mapped places of ours, which no list uses now.
        let word = |at: usize, k: usize| unsafe { (at as *mut u32).add(k) };
        for &a in &at {
            (0..64).for_each(|k| unsafe { word(a, k).write_volatile(7) });
        }
        drop(marked);
        let lists = [host.new_list().unwrap(), host.new_list().unwrap()];
        for list in &lists {
            assert!(list.budget().is_some());
            list.close();
        }
        // SAFETY: closed lists of ours on a queue of the test's, waited for.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&desc).unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.ExecuteCommandLists(&lists.each_ref().map(|l| Some(l.object().cast().unwrap())));
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            host.device.GetDeviceRemovedReason().unwrap();
        }
        let zeroed: Vec<usize> = at.iter().copied().filter(|&a| unsafe { word(a, 0).read_volatile() } == 0).collect();
        assert_eq!(zeroed.len(), 2);
        for &a in &at {
            let wants = if zeroed.contains(&a) { 0 } else { 7 };
            assert!((0..12).all(|k| unsafe { word(a, k).read_volatile() } == wants));
            assert!((12..64).all(|k| unsafe { word(a, k).read_volatile() } == 7));
        }
    }
}
