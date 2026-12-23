//! Where a submission's lists are parted into several `ExecuteCommandLists`
//! calls for the enhanced barriers' sake.
//!
//! A barrier with SyncBefore NONE says that nothing in the same call used the
//! subresources before it, one with SyncAfter NONE that nothing in it uses
//! them after (DirectX-Specs `D3D12EnhancedBarriers.md`; the debug layer's
//! message 1417). The title ends a texture of its alias pool with the second
//! kind (to UNDEFINED) and begins it with the first (from UNDEFINED), each in
//! a list of its own, and gives the queue up to some thirty lists at a time.
//! Where a list names what an earlier list of the call ended, or begins what
//! an earlier one used, the pair is not valid in one call. Between two calls
//! it is: the card finishes and flushes a call's work at its end.
//!
//! Of the two ways out, a cut or a wider barrier, this is the cut. A list is
//! closed long before it is known what is submitted with it, so a wider
//! barrier would have to be recorded for every texture that begins (some
//! hundreds a frame, each then waiting for all the card's work before it),
//! while a cut costs one more call (0.1 ms or so) in the few submissions that
//! need one. (An entry with NONE at a layout that is not UNDEFINED is widened
//! as it is recorded instead, `crate::barriers::defined_side`: the title
//! hardly has any.)
//!
//! From the larp project (3bd694ac6, "split submit scopes at terminal texture
//! accesses", and 85e4df3cb): that such pairs occur, and the cut. The form
//! here is ours: by subresource, and from the entries a list keeps anyway
//! (`crate::host` `HostList::entries`), so that recording does nothing more.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::barriers::{covers, overlap};
use crate::host::FastMap;

/// `LARP_BARRIER_SCOPES`, on unless `0`.
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if OFF.load(Relaxed) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf_flags::speed_on("LARP_BARRIER_SCOPES"))
}

/// The device test's way to the path without cuts.
#[cfg(test)]
static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One texture entry of a list's barriers, in the list's order: the texture
/// (its host copy's address) with its mips, slices and planes, the range,
/// and whether its SyncBefore (`begins`) and SyncAfter (`ends`) are NONE.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub(crate) key: usize,
    pub(crate) shape: [u32; 3],
    pub(crate) sub: [u32; 6],
    pub(crate) begins: bool,
    pub(crate) ends: bool,
}

const NONE: u32 = u32::MAX;

/// A range a list of the scope ended, and the next of the same texture.
struct Ended {
    sub: [u32; 6],
    next: u32,
}

/// The `ExecuteCommandLists` call the lists taken so far would go in.
#[derive(Default)]
pub(crate) struct Scope {
    /// What its lists ended and did not begin again, by texture: the first
    /// of the texture's chain in `ended`.
    at: FastMap<usize, u32>,
    ended: Vec<Ended>,
    /// The scope's first run.
    first: usize,
    /// Where the lists are parted: places in the submission's lists.
    cuts: Vec<usize>,
}

impl Scope {
    /// Empty, for a new submission, with its memory kept.
    pub(crate) fn begin(&mut self) {
        self.open(0);
        self.cuts.clear();
    }

    /// Run `first` begins a call of its own anyway (a fence is signalled
    /// before it).
    pub(crate) fn open(&mut self, first: usize) {
        self.first = first;
        self.at.clear();
        self.ended.clear();
    }

    /// Run `run`, whose lists start at `place`, is taken with the texture
    /// entries `entries`: the call is cut before it if it needs that.
    /// `live(i, entry)`: whether a subresource of the entry (the list's
    /// `i`th) is in a layout as
    /// the runs before leave it (one in UNDEFINED was ended already: in this
    /// call, which `ended` tells, or in an earlier one, and then nothing in
    /// this one used it). `named(first, entry)`: whether a run from `first`
    /// up to this one used the texture or has an entry of the range.
    pub(crate) fn take(
        &mut self,
        run: usize,
        place: usize,
        entries: impl Iterator<Item = Entry> + Clone,
        live: impl Fn(usize, &Entry) -> bool,
        named: impl Fn(usize, &Entry) -> bool,
    ) {
        let mut cut = false;
        if run > self.first {
            for (i, e) in entries.clone().enumerate() {
                cut = self.over(&e)
                    || e.begins
                        && live(i, &e)
                        // (What this list named itself before: no cut helps.)
                        && named(self.first, &e)
                        && !entries.clone().take(i).any(|p| p.key == e.key && overlap(p.sub, e.sub, e.shape));
                if cut {
                    break;
                }
            }
        }
        if cut {
            self.cuts.push(place);
            self.open(run);
        }
        for e in entries {
            if !self.at.is_empty() {
                self.begun(&e);
            }
            if e.ends {
                let next = self.at.insert(e.key, self.ended.len() as u32).unwrap_or(NONE);
                self.ended.push(Ended { sub: e.sub, next });
            }
        }
    }

    /// The list at `place` cannot share a call with those before it.
    pub(crate) fn cut_at(&mut self, place: usize) {
        self.cuts.push(place);
    }

    /// Whether `e` names something the scope's lists ended.
    fn over(&self, e: &Entry) -> bool {
        if self.at.is_empty() {
            return false;
        }
        let mut at = self.at.get(&e.key).copied().unwrap_or(NONE);
        while at != NONE {
            let ended = &self.ended[at as usize];
            if overlap(ended.sub, e.sub, e.shape) {
                return true;
            }
            at = ended.next;
        }
        false
    }

    /// `e` names ranges this same list ended before: those it covers whole
    /// are in use again. (One it covers in part stays: a cut too many at
    /// worst.)
    fn begun(&mut self, e: &Entry) {
        let Some(&head) = self.at.get(&e.key) else { return };
        let (mut head, mut last, mut at) = (head, NONE, head);
        while at != NONE {
            let Ended { sub, next } = self.ended[at as usize];
            if !covers(e.sub, sub, e.shape) {
                last = at;
            } else if last == NONE {
                head = next;
            } else {
                self.ended[last as usize].next = next;
            }
            at = next;
        }
        if head == NONE {
            self.at.remove(&e.key);
        } else {
            self.at.insert(e.key, head);
        }
    }

    /// The submission's cuts, counted: how it was parted, for [`calls`].
    pub(crate) fn parted(&self) -> &[usize] {
        if !self.cuts.is_empty() {
            CUT[0].fetch_add(1, Relaxed);
            CUT[1].fetch_add(self.cuts.len() as u64, Relaxed);
        }
        &self.cuts
    }
}

/// The calls the lists from place `from` up to `to` go in, parted at `cuts`
/// (places, rising): each a range of places, none empty.
pub(crate) fn calls(cuts: &[usize], from: usize, to: usize) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let inside = cuts.iter().copied().filter(move |&c| c > from && c < to);
    let starts = std::iter::once(from).chain(inside.clone());
    starts.zip(inside.chain([to])).map(|(a, b)| a..b).filter(|r| !r.is_empty())
}

/// Submissions parted, and their cuts; entries widened
/// (`crate::barriers::defined_side`).
static CUT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static WIDENED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn widened() {
    WIDENED.fetch_add(1, Relaxed);
}

/// At the frame-rate line: once a minute at most, and only with something
/// to say.
pub(crate) fn report() {
    static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if CUT[0].load(Relaxed) == 0 && WIDENED.load(Relaxed) == 0 {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|s| s.elapsed().as_secs() < 60) {
        return;
    }
    *said = Some(std::time::Instant::now());
    let [submissions, cuts, widened] = [&CUT[0], &CUT[1], &WIDENED].map(|c| c.swap(0, Relaxed));
    tracing::info!(
        "barriers: since the last such line {submissions} submissions parted at {cuts} places where a list uses a texture again whose use \
         an earlier list ended; {widened} barriers without a wait given one (LARP_BARRIER_SCOPES)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::barriers::WHOLE;

    const SHAPE: [u32; 3] = [4, 2, 1];
    fn mip(m: u32) -> [u32; 6] {
        [m, 1, 0, 2, 0, 1]
    }
    fn entry(key: usize, sub: [u32; 6], begins: bool, ends: bool) -> Entry {
        Entry { key, shape: SHAPE, sub, begins, ends }
    }
    fn ends(key: usize, sub: [u32; 6]) -> Entry {
        entry(key, sub, false, true)
    }
    fn begins(key: usize, sub: [u32; 6]) -> Entry {
        entry(key, sub, true, false)
    }
    fn plain(key: usize, sub: [u32; 6]) -> Entry {
        entry(key, sub, false, false)
    }

    /// The cuts of a submission of `lists`, each its entries and the
    /// textures its commands use; `gone`: textures in UNDEFINED before it.
    fn cuts(lists: &[(&[Entry], &[usize])], gone: &[usize]) -> Vec<usize> {
        let mut scope = Scope::default();
        scope.begin();
        for (i, (entries, _)) in lists.iter().enumerate() {
            // (Two places a run: a prelude and the list.)
            scope.take(
                i,
                2 * i,
                entries.iter().copied(),
                |_, e| {
                    let before = lists[..i].iter().flat_map(|l| l.0).rfind(|p| p.key == e.key && overlap(p.sub, e.sub, SHAPE));
                    before.map_or(!gone.contains(&e.key), |p| !p.ends)
                },
                |first, e| {
                    lists[first..i].iter().any(|(entries, used)| {
                        used.contains(&e.key) || entries.iter().any(|p| p.key == e.key && overlap(p.sub, e.sub, SHAPE))
                    })
                },
            );
        }
        scope.parted().to_vec()
    }

    #[test]
    fn a_texture_ended_in_one_list_and_named_in_a_later_one_parts_them() {
        assert_eq!(cuts(&[(&[ends(1, WHOLE)], &[]), (&[begins(1, WHOLE)], &[])], &[]), [2]);
        assert_eq!(cuts(&[(&[ends(1, mip(2))], &[]), (&[begins(1, WHOLE)], &[])], &[]), [2]);
        // By index: mip 2 of slice 1.
        assert_eq!(cuts(&[(&[ends(1, mip(2))], &[]), (&[begins(1, [6, 0, 0, 0, 0, 0])], &[])], &[]), [2]);
        assert_eq!(cuts(&[(&[ends(1, WHOLE)], &[]), (&[begins(2, WHOLE)], &[])], &[2]), []);
        assert_eq!(cuts(&[(&[plain(1, WHOLE)], &[1]), (&[plain(1, WHOLE)], &[1])], &[]), []);
    }

    #[test]
    fn ranges_that_do_not_overlap_do_not_part_them() {
        assert_eq!(cuts(&[(&[ends(1, mip(0))], &[]), (&[plain(1, mip(1))], &[])], &[]), []);
        assert_eq!(cuts(&[(&[ends(1, [0, 4, 0, 1, 0, 1])], &[]), (&[plain(1, [0, 4, 1, 1, 0, 1])], &[])], &[]), []);
        assert_eq!(cuts(&[(&[ends(1, mip(2))], &[]), (&[plain(1, [5, 0, 0, 0, 0, 0])], &[])], &[]), []);
    }

    /// The title makes a chain of mips so: mip 0 written in one list, the
    /// others begun in the next. What was ended in an earlier call is not
    /// used by the list that uses the texture's mip 0.
    #[test]
    fn a_mip_begun_beside_one_in_use_does_not_part_them() {
        let lists: [(&[Entry], &[usize]); 2] = [(&[begins(1, mip(0))], &[1]), (&[plain(1, mip(0)), begins(1, mip(1))], &[1])];
        assert_eq!(cuts(&lists, &[1]), []);
        // Were mip 1 not ended before, the first list may have used it.
        assert_eq!(cuts(&lists, &[]), [2]);
    }

    #[test]
    fn a_texture_used_and_then_begun_with_no_end_parts_them() {
        assert_eq!(cuts(&[(&[], &[1]), (&[begins(1, WHOLE)], &[])], &[]), [2]);
        assert_eq!(cuts(&[(&[], &[2]), (&[begins(1, WHOLE)], &[])], &[]), []);
        // Ended by the list itself first: valid against the earlier list,
        // and no cut mends what is inside one list.
        assert_eq!(cuts(&[(&[], &[1]), (&[ends(1, WHOLE), begins(1, WHOLE)], &[])], &[]), []);
    }

    #[test]
    fn a_texture_ended_and_begun_again_in_one_list_is_in_use() {
        let again = [ends(1, mip(0)), ends(1, mip(1)), begins(1, WHOLE)];
        assert_eq!(cuts(&[(&again, &[]), (&[plain(1, WHOLE)], &[])], &[]), []);
        // One mip begun again of two ended.
        let part = [ends(1, mip(0)), ends(1, mip(1)), begins(1, mip(0))];
        assert_eq!(cuts(&[(&part, &[]), (&[plain(1, mip(0))], &[])], &[]), []);
        assert_eq!(cuts(&[(&part, &[]), (&[plain(1, mip(1))], &[])], &[]), [2]);
        // Begun and ended in one list.
        assert_eq!(cuts(&[(&[begins(1, WHOLE), ends(1, WHOLE)], &[]), (&[begins(1, WHOLE)], &[])], &[1]), [2]);
    }

    #[test]
    fn three_lists_are_parted_only_where_needed() {
        let (e, b) = ([ends(1, WHOLE)], [begins(1, WHOLE)]);
        let other = [ends(2, WHOLE)];
        assert_eq!(cuts(&[(&e, &[]), (&other, &[]), (&b, &[1])], &[]), [4]);
        // What was ended before the cut is past: the third begins texture 2
        // with nothing of it in its own call.
        let third = [plain(1, WHOLE), begins(2, WHOLE)];
        assert_eq!(cuts(&[(&[e[0], other[0]], &[]), (&b, &[1]), (&third, &[])], &[]), [2]);
        assert_eq!(cuts(&[(&e, &[]), (&[begins(1, WHOLE), ends(1, WHOLE)], &[]), (&b, &[])], &[]), [2, 4]);
    }

    #[test]
    fn a_fence_between_two_lists_parts_them_already() {
        let mut scope = Scope::default();
        scope.begin();
        scope.take(0, 0, [ends(1, WHOLE)].into_iter(), |_, _| true, |_, _| false);
        scope.open(1);
        scope.take(1, 1, [begins(1, WHOLE)].into_iter(), |_, _| false, |_, _| panic!("no earlier run in the call"));
        assert!(scope.parted().is_empty());
    }

    #[test]
    fn the_calls_hold_every_list_once_and_none_is_empty() {
        let all = |cuts: &[usize], from, to| calls(cuts, from, to).collect::<Vec<_>>();
        assert_eq!(all(&[], 0, 5), [0..5]);
        assert_eq!(all(&[2, 4], 0, 5), [0..2, 2..4, 4..5]);
        assert_eq!(all(&[2, 4], 2, 4), [2..4]);
        assert_eq!(all(&[0, 3, 5], 0, 5), [0..3, 3..5]);
        assert_eq!(all(&[2, 2], 0, 3), [0..2, 2..3]);
        assert!(all(&[2], 3, 3).is_empty());
    }
}

#[cfg(test)]
mod device_test;
