//! What the registry goes without for want of memory, asked for again: a
//! texture the host refused, or upload memory for a texture's bytes. Kept as
//! refused, the texture read null until the title placed it anew: after a
//! moment short of memory some textures were missing for good.
//!
//! An entry's retry ([`Retry`], one per entry, gone with it) holds no bytes:
//! at its frame the texture thread makes the texture and reads the bytes
//! from title memory as they are then, and only then the upload goes in the
//! drains' queue, so that no drain waits for one. An upload queued
//! meanwhile has newer bytes and would run first: the retry's are dropped
//! ([`publish`]), and that upload has a retry of its own if it needs one.

use super::*;

/// An entry's upload to make again.
pub(super) struct Retry {
    hosted: Arc<Hosted>,
    shape: Arc<Shape>,
    /// The frame it is due in.
    at: u64,
}

/// The first frame a retry of the registry's is due in, at the earliest.
static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Retries handed to the texture thread by one drain, and their title bytes
/// (one at least): what was refused together comes back over some drains.
const AT_ONCE: usize = 16;
const AT_ONCE_BYTES: u64 = 16 << 20;

/// `late` went without its copy: its entry has it made again from frame
/// `at` on.
pub(super) fn owe(late: &Late, at: u64) {
    with_registry(|r| note(r, late, at));
}

fn note(r: &mut Registry, late: &Late, at: u64) {
    if !r.entries.get(&late.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &late.hosted)) {
        return;
    }
    let at = match r.retries.get(&late.address) {
        Some(old) if Arc::ptr_eq(&old.hosted, &late.hosted) => at.min(old.at),
        _ => at,
    };
    r.retries.insert(late.address, Retry { hosted: late.hosted.clone(), shape: late.shape.clone(), at });
    NEXT.fetch_min(at, Relaxed);
}

/// The retries due in this frame go to the texture thread.
pub(super) fn retries_due() {
    let frame = crate::frame::current();
    if NEXT.load(Relaxed) > frame {
        return;
    }
    for late in with_registry(|r| due(r, frame)) {
        if !send_late(&late) {
            read_again(&late);
        }
    }
}

fn due(r: &mut Registry, frame: u64) -> Vec<Arc<Late>> {
    let mut bytes = 0;
    let mut now = Vec::new();
    for (&address, retry) in r.retries.iter().filter(|(_, x)| x.at <= frame) {
        if now.len() >= AT_ONCE || !now.is_empty() && bytes + retry.shape.len > AT_ONCE_BYTES {
            break;
        }
        bytes += retry.shape.len;
        now.push(address);
    }
    let late = now
        .iter()
        .filter_map(|address| Some((*address, r.retries.remove(address)?)))
        // (A later event at the address made another texture.)
        .filter(|(address, x)| r.entries.get(address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &x.hosted)))
        .map(|(address, x)| {
            let asked = x.hosted.asked.load(Relaxed);
            Late::with(x.hosted, x.shape, address, Some(asked))
        })
        .collect();
    NEXT.store(r.retries.values().map(|x| x.at).min().unwrap_or(u64::MAX), Relaxed);
    late
}

/// The texture thread's part of a retry: the texture, its bytes, and the
/// upload into the drains' queue.
pub(super) fn read_again(late: &Arc<Late>) {
    read_texture_kept(late);
    // (A refused texture is noted again by the read.)
    let waits = matches!(*late.state(), Bytes::Waiting);
    if waits {
        owe(late, crate::frame::current() + 16 + stagger(late.address, 16));
        return;
    }
    with_registry(|r| with_queue(|q| publish(r, q, late, crate::frame::current())));
}

/// A retry whose bytes are read becomes an upload, unless its entry left or
/// a later upload of the texture was queued since it began.
fn publish(r: &mut Registry, q: &mut Queue, late: &Arc<Late>, frame: u64) -> bool {
    let Bytes::Read(Some(_), bytes) = *late.state() else { return false };
    let its = r.entries.get(&late.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &late.hosted));
    if !its || late.retry != Some(late.hosted.asked.load(Relaxed)) {
        q.bytes = q.bytes.saturating_sub(bytes);
        return false;
    }
    late.hosted.queued.fetch_add(1, Relaxed);
    late.hosted.asked.fetch_add(1, Relaxed);
    q.uploads.push(Pending { late: late.clone(), frame });
    filled(r, q, late.address, &late.hosted);
    true
}

/// Whether an upload into `hosted` may have slots to make ([`filled`]).
pub(super) fn to_fill(hosted: &Hosted) -> bool {
    NULLS.load(Relaxed) > 0 || hosted.again.load(Relaxed) != 0
}

/// An upload with the bytes of `hosted`, the texture of the entry at
/// `address`, is queued or sent: the slots that read null for want of a
/// texture there are made at the drain that has it.
pub(super) fn filled(r: &mut Registry, q: &mut Queue, address: u64, hosted: &Hosted) {
    hosted.filled.store(true, Relaxed);
    let slots = r.nulls.take(address);
    if !slots.is_empty() || hosted.again.load(Relaxed) != 0 {
        q.mirrors.extend(slots);
        told(address);
    }
}

/// How many slots [`Nulls`] has.
static NULLS: AtomicU64 = AtomicU64::new(0);

/// Slots that read null for want of memory, by slot and by the address their
/// record names.
#[derive(Default)]
pub(super) struct Nulls {
    slots: BTreeMap<u64, u64>,
    by_address: std::collections::BTreeSet<(u64, u64)>,
}

impl Nulls {
    pub(super) fn note(&mut self, slot: u64, address: u64) {
        self.forget(slot);
        self.slots.insert(slot, address);
        self.by_address.insert((address, slot));
        NULLS.store(self.slots.len() as u64, Relaxed);
    }

    pub(super) fn forget(&mut self, slot: u64) {
        if self.slots.is_empty() {
            return;
        }
        if let Some(address) = self.slots.remove(&slot) {
            self.by_address.remove(&(address, slot));
            NULLS.store(self.slots.len() as u64, Relaxed);
        }
    }

    fn take(&mut self, address: u64) -> Vec<u64> {
        self.within(address, address.saturating_add(1))
    }

    /// The memory `[start, end)` is released: nothing comes back there.
    pub(super) fn release(&mut self, start: u64, end: u64) {
        self.within(start, end);
    }

    fn within(&mut self, start: u64, end: u64) -> Vec<u64> {
        if self.slots.is_empty() {
            return Vec::new();
        }
        let slots: Vec<u64> = self.by_address.range((start, 0)..(end, 0)).map(|&(_, slot)| slot).collect();
        for &slot in &slots {
            self.forget(slot);
        }
        slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry with a texture at each of `at`, none made.
    fn placed_at(at: &[u64]) -> Registry {
        let mut r = Registry::default();
        for &address in at {
            let key = [3, 0, 0, 0, 64, 0, 64, (1 << 16) | 1, 28, 1, 0, 0, 0, 0];
            let shape = handle_shape(&key, 0).unwrap();
            let hosted = Arc::new(Hosted::described(&shape, NEW).unwrap());
            #[cfg(feature = "diagnostics")]
            let chain = Default::default();
            r.entries.insert(address, Entry {
                key, first: 0, serial: 1, kind: NEW, shape, hosted, hash: None, frame: 0,
                #[cfg(feature = "diagnostics")]
                chain,
            });
        }
        r
    }

    fn upload(r: &Registry, address: u64) -> Arc<Late> {
        let e = &r.entries[&address];
        e.hosted.asked.fetch_add(1, Relaxed);
        Late::new(e.hosted.clone(), e.shape.clone(), address)
    }

    /// `late` as after a read that found its memory (any buffer does here).
    fn read(late: &Late) {
        let host = crate::host::host().expect("a device");
        let (buffer, _) = host.upload_buffer(crate::hostmem::Pool::Upload, 256).expect("256 bytes");
        *late.state() = Bytes::Read(Some((buffer, 0)), 256);
    }

    #[test]
    fn one_retry_an_entry_and_none_past_its_entry() {
        let mut r = placed_at(&[0x1000, 0x2000]);
        let late = upload(&r, 0x1000);
        note(&mut r, &late, 9);
        note(&mut r, &late, 5);
        note(&mut r, &late, 7);
        assert_eq!((r.retries.len(), r.retries[&0x1000].at), (1, 5), "the earliest");
        assert!(due(&mut r, 4).is_empty());
        assert_eq!(due(&mut r, 5).len(), 1);
        assert!(due(&mut r, 5).is_empty(), "taken once");
        // Released, and placed again as another texture.
        note(&mut r, &late, 5);
        r.remove_entry(0x1000);
        assert!(r.retries.is_empty());
        note(&mut r, &late, 5);
        assert!(r.retries.is_empty());
        let other = placed_at(&[0x1000]).entries.remove(&0x1000).unwrap();
        r.entries.insert(0x1000, other);
        note(&mut r, &late, 5);
        assert!(r.retries.is_empty(), "the old texture's");
    }

    #[test]
    fn what_was_refused_together_comes_back_over_some_drains() {
        let all: Vec<u64> = (1..=100).map(|k| k << 16).collect();
        let mut r = placed_at(&all);
        for &a in &all {
            let late = upload(&r, a);
            note(&mut r, &late, 1);
        }
        let mut seen = Vec::new();
        while !r.retries.is_empty() {
            let now = due(&mut r, 1);
            assert!((1..=AT_ONCE).contains(&now.len()));
            seen.extend(now.iter().map(|l| l.address));
        }
        assert_eq!(seen, all);
    }

    #[test]
    fn a_retry_never_follows_a_newer_upload() {
        let mut r = placed_at(&[0x1000]);
        let first = upload(&r, 0x1000);
        note(&mut r, &first, 1);
        let again = due(&mut r, 1).remove(0);
        read(&again);
        // The title wrote the texture anew while the retry was read.
        let newer = upload(&r, 0x1000);
        let mut q = Queue::default();
        q.uploads.push(Pending { late: newer.clone(), frame: 1 });
        q.bytes = 256;
        assert!(!publish(&mut r, &mut q, &again, 1));
        assert!(q.uploads.len() == 1 && Arc::ptr_eq(&q.uploads[0].late, &newer) && q.bytes == 0);
        // One begun after it goes in behind it.
        note(&mut r, &newer, 2);
        let again = due(&mut r, 2).remove(0);
        read(&again);
        assert!(publish(&mut r, &mut q, &again, 2));
        assert!(q.uploads.len() == 2 && Arc::ptr_eq(&q.uploads[1].late, &again));
        // One whose memory went meanwhile does not.
        note(&mut r, &newer, 3);
        let again = due(&mut r, 3).remove(0);
        r.remove_entry(0x1000);
        read(&again);
        assert!(!publish(&mut r, &mut q, &again, 3));
    }

    #[test]
    fn the_null_slots_of_an_address_are_made_with_its_fill() {
        let mut r = placed_at(&[0x1000]);
        for slot in 0..500 {
            r.nulls.note(slot, 0x1000);
        }
        r.nulls.note(7, 0x2000);
        r.nulls.note(501, 0x3000);
        r.nulls.forget(8);
        r.nulls.release(0x3000, 0x4000);
        let mut q = Queue::default();
        let hosted = r.entries[&0x1000].hosted.clone();
        filled(&mut r, &mut q, 0x1000, &hosted);
        assert_eq!(q.mirrors, (0..500).filter(|s| ![7, 8].contains(s)).collect::<Vec<_>>());
        assert!(hosted.filled.load(Relaxed));
        assert_eq!(r.nulls.take(0x2000), [7]);
        assert!(r.nulls.slots.is_empty() && r.nulls.by_address.is_empty());
    }

    #[test]
    fn a_refused_texture_is_asked_for_at_a_bounded_rate() {
        assert_eq!((1..8).map(again_after).collect::<Vec<_>>(), [0, 4, 16, 64, 256, 256, 256]);
        for seed in 0..1000 {
            assert!(stagger(seed, 16) <= 16 && stagger(seed, 0) == 0);
        }
    }

    #[test]
    fn first_fills_are_read_ahead_of_refills_in_their_order() {
        let mut lanes = Lanes::new();
        for (k, urgent) in [(1, false), (2, true), (3, false), (4, true)] {
            lanes.push(k, urgent);
        }
        let got: Vec<i32> = std::iter::from_fn(|| lanes.pop()).collect();
        assert_eq!(got, [2, 4, 1, 3]);
    }
}
