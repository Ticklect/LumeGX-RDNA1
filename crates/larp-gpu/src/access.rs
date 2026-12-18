//! The access duties of a view table at a bind: what a list must do for the
//! memory of the entries a stage reads (`crate::draw`'s `readable`), done
//! once per list and member and redone only when what it stood under moves.
//!
//! An [`AccessGroup`] is an immutable description of a table's members by
//! slot: which slots need any work in a list (`members`), and which name a
//! view whose use, where the stage's plan writes it, is unordered (`uav`).
//! It is made once per table content (a list's entries, a published span).
//! A list's record of what it did for a group, [`GroupDone`], is kept by the
//! binding state in [`Groups`], by the group's dense index, and stands under
//! the list's number, the state's live serial, the list's refresh epoch, its
//! count of texture writes and the count of buffer-object locks opened. A
//! bind asks for `plan & members & !done`: one load and one AND a word.
//!
//! Work done for a member stands for as long as [`Stands`] says: until the
//! list's refreshes are emptied (a mirrored buffer's refresh step), until a
//! texture of the list is written (a texture's read note), until a write
//! lock on a buffer object opens, or while the list stands (a copy the list
//! holds, a view of nothing). A read never stands for an unordered use: the
//! two are kept apart.
//!
//! A transient table's members are a list-local group instead
//! ([`Groups::local`]): no shared index, lock or count. It is found by its
//! members as the list binds them (slot, class, word), so a fill with the
//! same members as one the list already worked finds that record and its
//! work done, under the same checks: the list's number, the live serial,
//! the refresh epoch, the texture writes, the locks opened. A same word in a
//! same live state is a same view (the staged slots' order, `crate::draw`'s
//! `Seen`); a slot of the list's own is never another entry's while it
//! stands. A table with no member has no group at all.
//!
//! Switches (all off by default):
//! - `LARP_ACCESS_GPU_WRITE_ONCE`: a list declares a range shaders write
//!   once per refresh epoch (`HostList::defer_gpu_write`).
//! - `LARP_ACCESS_CLASSES`: a standing list's entries are owed again by what
//!   their work stood under: textures at a texture write, buffers when the
//!   refreshes are emptied, not both at either; a view of nothing stands for
//!   the list.
//! - `LARP_ACCESS_GROUPS` (with `LARP_ACCESS_CLASSES`): a standing list owes
//!   its entries again from its class masks, a word at a time, with no walk
//!   of every entry.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// A switch read once: on unless `0` or `off`.
fn switch(cell: &AtomicU8, name: &str) -> bool {
    match cell.load(Relaxed) {
        2 => {
            let on = crate::perf_flags::speed_on(name);
            cell.store(u8::from(on), Relaxed);
            on
        }
        on => on == 1,
    }
}

/// `LARP_ACCESS_GPU_WRITE_ONCE`.
#[inline]
pub(crate) fn gpu_write_once() -> bool {
    static ON: AtomicU8 = AtomicU8::new(2);
    switch(&ON, "LARP_ACCESS_GPU_WRITE_ONCE")
}

/// `LARP_ACCESS_CLASSES`, also on with [`groups`].
#[inline]
pub(crate) fn classes() -> bool {
    static ON: AtomicU8 = AtomicU8::new(2);
    switch(&ON, "LARP_ACCESS_CLASSES") || groups()
}

/// `LARP_ACCESS_GROUPS`.
#[inline]
pub(crate) fn groups() -> bool {
    static ON: AtomicU8 = AtomicU8::new(2);
    switch(&ON, "LARP_ACCESS_GROUPS")
}

/// What the access duties read of a host list: its number (moved at every
/// reset, the end of every note it holds), how often its refreshes were
/// emptied, how often a texture it names went from another use to a write.
pub(crate) trait ListEpochs {
    fn list_id(&self) -> u64;
    fn refresh_epoch(&self) -> u64;
    fn texture_writes(&self) -> u64;
}

impl ListEpochs for crate::host::HostList {
    #[inline]
    fn list_id(&self) -> u64 {
        self.id()
    }
    #[inline]
    fn refresh_epoch(&self) -> u64 {
        self.refresh_key().1
    }
    #[inline]
    fn texture_writes(&self) -> u64 {
        crate::host::HostList::texture_writes(self)
    }
}

/// How long the work done for a member stands in a list (the values are
/// `crate::draw`'s `Lasts`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Stands {
    /// Until the list's refreshes are emptied.
    Buffers = 0,
    /// Until a write lock on a buffer object opens (`crate::bufobj::opened`).
    Opening = 1,
    /// While the list stands.
    List = 2,
    /// Until a texture of the list is written (`HostList::texture_writes`).
    Textures = 3,
}

const STANDS: usize = 4;

/// Members by slot, a bit each, by how long their work stands, and all of
/// them together.
#[derive(Default, Clone)]
pub(crate) struct Sets {
    by: [Vec<u64>; STANDS],
    all: Vec<u64>,
}

#[allow(dead_code)]
impl Sets {
    /// None.
    pub(crate) fn clear(&mut self) {
        self.by.iter_mut().for_each(Vec::clear);
        self.all.clear();
    }

    /// Slot `k`'s work done, standing `s`.
    pub(crate) fn put(&mut self, k: u32, s: Stands) {
        let (w, bit) = (k as usize / 64, 1u64 << (k % 64));
        if w >= self.all.len() {
            self.all.resize(w + 1, 0);
            self.by.iter_mut().for_each(|v| v.resize(w + 1, 0));
        }
        for v in &mut self.by {
            v[w] &= !bit;
        }
        self.by[s as usize][w] |= bit;
        self.all[w] |= bit;
    }

    /// Slot `k`'s work no longer done.
    pub(crate) fn remove(&mut self, k: u32) {
        let (w, bit) = (k as usize / 64, 1u64 << (k % 64));
        if w < self.all.len() {
            for v in &mut self.by {
                v[w] &= !bit;
            }
            self.all[w] &= !bit;
        }
    }

    /// Whether slot `k`'s work is done.
    #[inline]
    pub(crate) fn has(&self, k: u32) -> bool {
        self.all.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }

    /// Word `w` of the slots done.
    #[inline]
    pub(crate) fn word(&self, w: usize) -> u64 {
        self.all.get(w).copied().unwrap_or(0)
    }

    /// The slots whose work stands `s`, as words.
    pub(crate) fn of(&self, s: Stands) -> &[u64] {
        &self.by[s as usize]
    }

    /// What stood `s` is no longer done; calls `undone` with each slot.
    pub(crate) fn empty(&mut self, s: Stands, mut undone: impl FnMut(u32)) {
        let Self { by, all } = self;
        for (w, word) in by[s as usize].iter_mut().enumerate() {
            let mut bits = std::mem::take(word);
            all[w] &= !bits;
            while bits != 0 {
                undone(w as u32 * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
    }
}

// (Read by the published spans' binds; the standing lists use the class
// masks alone.)
#[allow(dead_code)]
/// Dense group indices free for a new group (recycled at a group's drop:
/// a stale record at the index is told apart by the group's serial).
static FREE: Mutex<Vec<u32>> = Mutex::new(Vec::new());
#[allow(dead_code)]
static NEXT_INDEX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[allow(dead_code)]
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

#[allow(dead_code)]
/// One entry of a table for [`AccessGroup::of`]: its slot, whether its
/// layout's use is unordered access, whether it needs any work in a list (a
/// view of nothing, a slot past the heap, a place of fed bytes needs none).
#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupEntry {
    pub(crate) slot: u32,
    pub(crate) unordered: bool,
    pub(crate) member: bool,
}

#[allow(dead_code)]
/// The members of a table that need any work in a list (module notes).
pub(crate) struct AccessGroup {
    index: u32,
    serial: u64,
    members: Box<[u64]>,
    uav: Box<[u64]>,
    /// The member slots, in order (member `i` is at `slots[i]`).
    slots: Box<[u32]>,
}

#[allow(dead_code)]
impl AccessGroup {
    /// The group of `entries` (any order; a slot named twice is one member).
    pub(crate) fn of(entries: &[GroupEntry]) -> Arc<AccessGroup> {
        #[cfg(test)]
        MADE_HERE.with(|n| n.set(n.get() + 1));
        let words = entries.iter().filter(|e| e.member).map(|e| e.slot as usize / 64 + 1).max().unwrap_or(0);
        let (mut members, mut uav) = (vec![0u64; words], vec![0u64; words]);
        for e in entries.iter().filter(|e| e.member) {
            let (w, bit) = (e.slot as usize / 64, 1u64 << (e.slot % 64));
            members[w] |= bit;
            if e.unordered {
                uav[w] |= bit;
            }
        }
        let mut slots = Vec::new();
        for (w, &word) in members.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                slots.push(w as u32 * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        let index = FREE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .unwrap_or_else(|| NEXT_INDEX.fetch_add(1, Relaxed));
        Arc::new(AccessGroup {
            index,
            serial: NEXT_SERIAL.fetch_add(1, Relaxed),
            members: members.into(),
            uav: uav.into(),
            slots: slots.into(),
        })
    }

    /// Its dense index (a list's record is at it in [`Groups`]).
    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    /// No member: a bind of it has nothing to do.
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(crate) fn member(&self, k: u32) -> bool {
        self.members.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }

    pub(crate) fn unordered(&self, k: u32) -> bool {
        self.uav.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }

    /// The member slots, in order.
    pub(crate) fn slots(&self) -> &[u32] {
        &self.slots
    }
}

impl Drop for AccessGroup {
    fn drop(&mut self) {
        FREE.lock().unwrap_or_else(|e| e.into_inner()).push(self.index);
    }
}

#[allow(dead_code)]
/// A use of a member at a bind: a read (any use that does not write), or
/// unordered access, which a read's work never stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Use {
    Read,
    Unordered,
}

#[allow(dead_code)]
/// What a list did for a group ([`Groups`]).
#[derive(Default)]
pub(crate) struct GroupDone {
    serial: u64,
    list: u64,
    live: u64,
    refresh: u64,
    textures: u64,
    opened: u64,
    read: Sets,
    unordered: Sets,
}

#[allow(dead_code)]
impl GroupDone {
    /// Brought to what `list` stands under now: emptied at another group,
    /// list or live serial; of what stood until a count that moved.
    fn now<L: ListEpochs + ?Sized>(&mut self, serial: u64, list: &L, live: u64, opened: u64) {
        let id = list.list_id();
        if self.serial != serial || self.list != id || self.live != live {
            (self.serial, self.list, self.live) = (serial, id, live);
            (self.refresh, self.textures, self.opened) = (list.refresh_epoch(), list.texture_writes(), opened);
            self.read.clear();
            self.unordered.clear();
            return;
        }
        let mut empty = |s: Stands| {
            self.read.empty(s, |_| {});
            self.unordered.empty(s, |_| {});
        };
        let refresh = list.refresh_epoch();
        if refresh != self.refresh {
            self.refresh = refresh;
            empty(Stands::Buffers);
        }
        let textures = list.texture_writes();
        if textures != self.textures {
            self.textures = textures;
            empty(Stands::Textures);
        }
        if opened != self.opened {
            self.opened = opened;
            empty(Stands::Opening);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Shared groups made by the calling thread (a test's: no index, lock or
    /// allocation where none is made).
    static MADE_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Shared groups the calling thread made, for a test.
#[cfg(test)]
pub(crate) fn made_here() -> u64 {
    MADE_HERE.with(std::cell::Cell::get)
}

/// One member of a list-local group ([`Groups::local`]): its slot, whether
/// its layout's use is unordered, and what names it in the list (the entry
/// with its class and the word bound): two members are the same work only
/// where all three are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LocalMember {
    pub(crate) slot: u32,
    pub(crate) unordered: bool,
    pub(crate) tag: u64,
}

/// A list-local group's place in its state's [`Groups`] and the serial it
/// was made under there (another member set made at the place since: not
/// this one).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Local {
    at: u32,
    serial: u64,
}

/// Places of list-local groups a state keeps (one member set each, the
/// last one to land there by its hash).
const LOCAL_PLACES: usize = 256;

/// A list-local group: a member set, its masks and the list's record of
/// what it did for it. Its vectors are kept for the next set at the place.
#[derive(Default)]
struct LocalGroup {
    serial: u64,
    hash: u64,
    scope: [u64; 2],
    key: Vec<LocalMember>,
    members: Vec<u64>,
    uav: Vec<u64>,
    done: GroupDone,
}

#[allow(dead_code)]
/// A binding state's records of what its list did for each group, by the
/// group's dense index; and its list-local groups (a transient table's
/// members, [`Groups::local`]), by their members.
#[derive(Default)]
pub(crate) struct Groups {
    by: Vec<GroupDone>,
    local: Vec<LocalGroup>,
    local_serial: u64,
}

/// The members of a group a bind must work now ([`Groups::ask`]), from its
/// masks and the list's record `d` of it under `serial`.
#[allow(clippy::too_many_arguments)]
fn ask_masks<L: ListEpochs + ?Sized>(
    d: &mut GroupDone,
    serial: u64,
    members: &[u64],
    uav: &[u64],
    list: &L,
    live: u64,
    opened: u64,
    reads: &[u64],
    writes: &[u64],
    picks: &[u32],
    todo: &mut Vec<u64>,
) -> u32 {
    d.now(serial, list, live, opened);
    let words = members.len();
    todo.resize(words, 0);
    let mut n = 0;
    for w in 0..words.min(reads.len()) {
        let named = reads[w] & members[w];
        if named == 0 {
            continue;
        }
        let unordered = named & writes.get(w).copied().unwrap_or(0) & uav[w];
        let t = (named & !unordered & !d.read.word(w)) | (unordered & !d.unordered.word(w));
        todo[w] = t;
        n += t.count_ones();
    }
    for &k in picks {
        let (w, bit) = (k as usize / 64, 1u64 << (k % 64));
        if w < words && members[w] & bit != 0 && todo[w] & bit == 0 {
            let named = reads.get(w).is_some_and(|r| r & bit != 0);
            if !named && !d.read.has(k) {
                todo[w] |= bit;
                n += 1;
            }
        }
    }
    n
}

/// Marks member `k`'s work in `d` ([`Groups::mark`]).
fn mark_done(d: &mut GroupDone, k: u32, used: Use, stands: Stands) {
    d.read.put(k, stands);
    if used == Use::Unordered {
        d.unordered.put(k, stands);
    }
}

#[allow(dead_code)]
impl Groups {
    fn at(&mut self, group: &AccessGroup) -> &mut GroupDone {
        let i = group.index as usize;
        if i >= self.by.len() {
            self.by.resize_with(i + 1, GroupDone::default);
        }
        &mut self.by[i]
    }

    /// The list-local group of `members` (sorted by slot, a slot once) in
    /// `scope` (the view heap, the state's part): the one made already at
    /// its place if it is that set, whose record of the list's work goes
    /// on under the same checks as a shared group's ([`Groups::ask`]); else
    /// made there now, in the place's kept memory, nothing done for it.
    /// Whether it was found. No lock, no shared index: the state's alone.
    pub(crate) fn local(&mut self, members: &[LocalMember], scope: [u64; 2]) -> (Local, bool) {
        let mut hash = scope[0].wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ scope[1];
        for m in members {
            hash = (hash.rotate_left(5) ^ (u64::from(m.slot) << 1 | u64::from(m.unordered)) ^ m.tag)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        if self.local.is_empty() {
            self.local.resize_with(LOCAL_PLACES, LocalGroup::default);
        }
        let at = (hash >> 32) as usize % LOCAL_PLACES;
        let g = &mut self.local[at];
        if g.serial != 0 && g.hash == hash && g.scope == scope && g.key == members {
            return (Local { at: at as u32, serial: g.serial }, true);
        }
        self.local_serial += 1;
        g.serial = self.local_serial;
        (g.hash, g.scope) = (hash, scope);
        g.key.clear();
        g.key.extend_from_slice(members);
        let words = members.iter().map(|m| m.slot as usize / 64 + 1).max().unwrap_or(0);
        for v in [&mut g.members, &mut g.uav] {
            v.clear();
            v.resize(words, 0);
        }
        for m in members {
            let (w, bit) = (m.slot as usize / 64, 1u64 << (m.slot % 64));
            g.members[w] |= bit;
            if m.unordered {
                g.uav[w] |= bit;
            }
        }
        (Local { at: at as u32, serial: g.serial }, false)
    }

    /// [`Groups::ask`] of a list-local group; none if another member set
    /// took its place since (the caller makes it again).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ask_local<L: ListEpochs + ?Sized>(
        &mut self,
        list: &L,
        live: u64,
        opened: u64,
        group: Local,
        reads: &[u64],
        writes: &[u64],
        picks: &[u32],
        todo: &mut Vec<u64>,
    ) -> Option<u32> {
        todo.clear();
        let g = self.local.get_mut(group.at as usize).filter(|g| g.serial == group.serial)?;
        Some(ask_masks(&mut g.done, g.serial, &g.members, &g.uav, list, live, opened, reads, writes, picks, todo))
    }

    /// [`Groups::seed_local`] of a shared group: member `k` made ready for a read in `list`
    /// under the epochs now, standing `stands` (an exception the list resolved at its first
    /// bind of the group's table). Never for an unordered use.
    pub(crate) fn seed<L: ListEpochs + ?Sized>(&mut self, list: &L, live: u64, opened: u64, group: &AccessGroup, k: u32, stands: Stands) {
        if group.member(k) {
            let d = self.at(group);
            d.now(group.serial, list, live, opened);
            mark_done(d, k, Use::Read, stands);
        }
    }

    /// Member `k` of a list-local group made ready for a read in `list` under the epochs now
    /// (the list's record brought to them first), standing `stands`: work the list did for it
    /// before its first ask (an exception resolved where its table was published). Never for an
    /// unordered use.
    pub(crate) fn seed_local<L: ListEpochs + ?Sized>(&mut self, list: &L, live: u64, opened: u64, group: Local, k: u32, stands: Stands) {
        let Some(g) = self.local.get_mut(group.at as usize).filter(|g| g.serial == group.serial) else {
            return;
        };
        if g.members.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
            g.done.now(g.serial, list, live, opened);
            mark_done(&mut g.done, k, Use::Read, stands);
        }
    }

    /// [`Groups::mark`] of a list-local group.
    pub(crate) fn mark_local(&mut self, group: Local, k: u32, used: Use, stands: Stands) {
        let Some(g) = self.local.get_mut(group.at as usize).filter(|g| g.serial == group.serial) else {
            return;
        };
        let member = g.members.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
        if member && g.done.serial == g.serial {
            mark_done(&mut g.done, k, used, stands);
        }
    }

    /// The members of `group` a bind of `list` must work now, as bits by
    /// slot into `todo` (emptied first): those the plan reads (`reads`, by
    /// slot, and `picks`, slots it selects beside them) whose work for that
    /// use is not done in the list under what it stood under. A slot is an
    /// unordered use where the plan writes it (`writes`) and the group's
    /// layout names it so. `live`: the state's live serial; `opened`:
    /// `crate::bufobj::opened` as the bind read it. How many.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ask<L: ListEpochs + ?Sized>(
        &mut self,
        list: &L,
        live: u64,
        opened: u64,
        group: &AccessGroup,
        reads: &[u64],
        writes: &[u64],
        picks: &[u32],
        todo: &mut Vec<u64>,
    ) -> u32 {
        todo.clear();
        if group.is_empty() {
            return 0;
        }
        let d = self.at(group);
        ask_masks(d, group.serial, &group.members, &group.uav, list, live, opened, reads, writes, picks, todo)
    }

    /// The work of member `k` of `group` for `used` is done in the list the
    /// last [`Groups::ask`] was for, standing `stands`. (An unordered use's
    /// work holds a read's.) Work that stands for no later use is not marked.
    pub(crate) fn mark(&mut self, group: &AccessGroup, k: u32, used: Use, stands: Stands) {
        if !group.member(k) {
            return;
        }
        let d = self.at(group);
        if d.serial != group.serial {
            return;
        }
        mark_done(d, k, used, stands);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct List {
        id: u64,
        refresh: u64,
        textures: u64,
        /// The notes the list's work leaves (texture names for the order
        /// between the queues), emptied at a reset.
        notes: Vec<u32>,
    }

    impl ListEpochs for List {
        fn list_id(&self) -> u64 {
            self.id
        }
        fn refresh_epoch(&self) -> u64 {
            self.refresh
        }
        fn texture_writes(&self) -> u64 {
            self.textures
        }
    }

    impl List {
        fn reset(&mut self) {
            self.id += 100;
            self.notes.clear();
        }
    }

    fn bits(slots: &[u32]) -> Vec<u64> {
        let mut v = vec![0u64; slots.iter().map(|&k| k as usize / 64 + 1).max().unwrap_or(0)];
        for &k in slots {
            v[k as usize / 64] |= 1 << (k % 64);
        }
        v
    }

    fn slots_of(todo: &[u64]) -> Vec<u32> {
        let mut out = Vec::new();
        for (w, &word) in todo.iter().enumerate() {
            let mut b = word;
            while b != 0 {
                out.push(w as u32 * 64 + b.trailing_zeros());
                b &= b - 1;
            }
        }
        out
    }

    /// A bind: the asked members worked, each marked with how long it stands.
    fn bind(
        groups: &mut Groups,
        list: &mut List,
        live: u64,
        group: &AccessGroup,
        reads: &[u32],
        writes: &[u32],
        stands: impl Fn(u32) -> Option<Stands>,
    ) -> Vec<u32> {
        let mut todo = Vec::new();
        groups.ask(&*list, live, 0, group, &bits(reads), &bits(writes), &[], &mut todo);
        let worked = slots_of(&todo);
        for &k in &worked {
            list.notes.push(k);
            let used = if writes.contains(&k) && group.unordered(k) { Use::Unordered } else { Use::Read };
            if let Some(s) = stands(k) {
                groups.mark(group, k, used, s);
            }
        }
        worked
    }

    fn entries(slots: &[(u32, bool)]) -> Vec<GroupEntry> {
        slots.iter().map(|&(slot, unordered)| GroupEntry { slot, unordered, member: true }).collect()
    }

    // Slot 0 a texture, 1 a mirrored buffer, 2 a held copy, 70 a buffer
    // object's copy.
    fn stands(k: u32) -> Option<Stands> {
        Some(match k {
            0 => Stands::Textures,
            1 => Stands::Buffers,
            70 => Stands::Opening,
            _ => Stands::List,
        })
    }

    #[test]
    fn done_once_per_list() {
        let g = AccessGroup::of(&entries(&[(0, false), (1, false), (2, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands), vec![0, 1, 2]);
        assert!(bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands).is_empty());
        // Another plan reading fewer of them: nothing.
        assert!(bind(&mut groups, &mut list, 1, &g, &[1], &[], stands).is_empty());
    }

    #[test]
    fn texture_write_redoes_textures_only() {
        let g = AccessGroup::of(&entries(&[(0, false), (1, false), (2, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands);
        list.textures += 1;
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands), vec![0]);
    }

    #[test]
    fn refreshes_emptied_redoes_buffers_only() {
        let g = AccessGroup::of(&entries(&[(0, false), (1, false), (2, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands);
        list.refresh += 1;
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands), vec![1]);
    }

    #[test]
    fn lock_opened_redoes_objects_only() {
        let g = AccessGroup::of(&entries(&[(1, false), (70, false)]));
        let (mut groups, list) = (Groups::default(), List { id: 1, ..List::default() });
        let mut todo = Vec::new();
        let reads = bits(&[1, 70]);
        assert_eq!(groups.ask(&list, 1, 0, &g, &reads, &[], &[], &mut todo), 2);
        groups.mark(&g, 1, Use::Read, Stands::Buffers);
        groups.mark(&g, 70, Use::Read, Stands::Opening);
        assert_eq!(groups.ask(&list, 1, 0, &g, &reads, &[], &[], &mut todo), 0);
        assert_eq!(groups.ask(&list, 1, 1, &g, &reads, &[], &[], &mut todo), 1);
        assert_eq!(slots_of(&todo), vec![70]);
    }

    #[test]
    fn another_list_or_serial_redoes_all() {
        let g = AccessGroup::of(&entries(&[(0, false), (1, false), (2, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands);
        let mut other = List { id: 2, ..List::default() };
        assert_eq!(bind(&mut groups, &mut other, 1, &g, &[0, 1, 2], &[], stands), vec![0, 1, 2]);
        // Back on the first list after the second: its record was the
        // second's (one record a group per state), so all again.
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[0, 1, 2], &[], stands), vec![0, 1, 2]);
        assert_eq!(bind(&mut groups, &mut list, 2, &g, &[0, 1, 2], &[], stands), vec![0, 1, 2]);
        assert!(bind(&mut groups, &mut list, 2, &g, &[0, 1, 2], &[], stands).is_empty());
    }

    #[test]
    fn a_read_never_stands_for_an_unordered_use() {
        let g = AccessGroup::of(&entries(&[(1, true), (2, true)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        // Read by one plan: done for reads.
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[1, 2], &[], stands), vec![1, 2]);
        // Written by another: owed for the unordered use.
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[1, 2], &[1, 2], stands), vec![1, 2]);
        // An unordered use whose work does not stand (declared each bind).
        let g3 = AccessGroup::of(&entries(&[(1, true)]));
        let none = |_| None;
        assert_eq!(bind(&mut groups, &mut list, 1, &g3, &[1], &[1], none), vec![1]);
        assert_eq!(bind(&mut groups, &mut list, 1, &g3, &[1], &[1], none), vec![1]);
        // Unordered work that stands also holds a read.
        let g2 = AccessGroup::of(&entries(&[(5, true)]));
        assert_eq!(bind(&mut groups, &mut list, 1, &g2, &[5], &[5], stands), vec![5]);
        assert!(bind(&mut groups, &mut list, 1, &g2, &[5], &[], stands).is_empty());
    }

    #[test]
    fn a_write_where_the_layout_reads_is_a_read() {
        // The plan writes slot 1, the layout names a read there: no unordered work.
        let g = AccessGroup::of(&entries(&[(1, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[1], &[], stands), vec![1]);
        assert!(bind(&mut groups, &mut list, 1, &g, &[1], &[1], stands).is_empty());
    }

    #[test]
    fn a_hit_leaves_the_notes_and_a_reset_redoes_them() {
        let g = AccessGroup::of(&entries(&[(0, false), (1, false)]));
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        bind(&mut groups, &mut list, 1, &g, &[0, 1], &[], stands);
        assert!(bind(&mut groups, &mut list, 1, &g, &[0, 1], &[], stands).is_empty());
        // The hit left the list's notes in place.
        assert_eq!(list.notes, vec![0, 1]);
        // A reset ends the notes and moves the number: worked again.
        list.reset();
        assert_eq!(bind(&mut groups, &mut list, 1, &g, &[0, 1], &[], stands), vec![0, 1]);
        assert_eq!(list.notes, vec![0, 1]);
    }

    #[test]
    fn picks_and_non_members() {
        let g = AccessGroup::of(&[
            GroupEntry { slot: 3, unordered: false, member: true },
            GroupEntry { slot: 4, unordered: false, member: false },
            GroupEntry { slot: 130, unordered: false, member: true },
        ]);
        assert_eq!(g.slots(), &[3, 130]);
        let (mut groups, list) = (Groups::default(), List { id: 1, ..List::default() });
        let mut todo = Vec::new();
        // Nothing named; picked: 4 (no member), 130, 999 (past the group).
        assert_eq!(groups.ask(&list, 1, 0, &g, &[], &[], &[4, 130, 999], &mut todo), 1);
        assert_eq!(slots_of(&todo), vec![130]);
        groups.mark(&g, 130, Use::Read, Stands::List);
        groups.mark(&g, 4, Use::Read, Stands::List);
        assert_eq!(groups.ask(&list, 1, 0, &g, &[], &[], &[4, 130], &mut todo), 0);
    }

    #[test]
    fn a_recycled_index_is_another_group() {
        let (mut groups, list) = (Groups::default(), List { id: 1, ..List::default() });
        let mut todo = Vec::new();
        let g = AccessGroup::of(&entries(&[(0, false)]));
        groups.ask(&list, 1, 0, &g, &bits(&[0]), &[], &[], &mut todo);
        groups.mark(&g, 0, Use::Read, Stands::List);
        let index = g.index();
        drop(g);
        // (Other tests make groups at the same time: take indices until
        // this one comes back, or give up.)
        let mut held = Vec::new();
        for _ in 0..64 {
            let h = AccessGroup::of(&entries(&[(0, false)]));
            if h.index() == index {
                assert_eq!(groups.ask(&list, 1, 0, &h, &bits(&[0]), &[], &[], &mut todo), 1);
                return;
            }
            held.push(h);
        }
    }

    fn members(of: &[(u32, bool, u64)]) -> Vec<LocalMember> {
        of.iter().map(|&(slot, unordered, tag)| LocalMember { slot, unordered, tag }).collect()
    }

    /// A bind of a list-local group, as [`bind`] of a shared one.
    fn bind_local(groups: &mut Groups, list: &List, live: u64, set: &[LocalMember], reads: &[u32]) -> (Vec<u32>, bool) {
        let (h, found) = groups.local(set, [1, 0]);
        let mut todo = Vec::new();
        groups.ask_local(list, live, 0, h, &bits(reads), &[], &[], &mut todo).unwrap();
        let worked = slots_of(&todo);
        for &k in &worked {
            groups.mark_local(h, k, Use::Read, stands(k).unwrap());
        }
        (worked, found)
    }

    #[test]
    fn an_equivalent_member_set_in_one_list_is_worked_once() {
        let set = members(&[(0, false, 10), (1, false, 11), (2, false, 12)]);
        let (mut groups, mut list) = (Groups::default(), List { id: 1, ..List::default() });
        assert_eq!(bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]), (vec![0, 1, 2], false));
        // Another fill with the same members: found, nothing to do, nothing made.
        let made = made_here();
        assert_eq!(bind_local(&mut groups, &list, 1, &set.clone(), &[0, 1, 2]), (vec![], true));
        assert_eq!(made_here(), made);
        // A member bound to another word is another set: all again.
        let other = members(&[(0, false, 10), (1, false, 99), (2, false, 12)]);
        assert_eq!(bind_local(&mut groups, &list, 1, &other, &[0, 1, 2]).0, vec![0, 1, 2]);
        // A texture write between them: the texture again; a refresh: the buffer again.
        bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]);
        list.textures += 1;
        assert_eq!(bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]), (vec![0], true));
        list.refresh += 1;
        assert_eq!(bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]), (vec![1], true));
        assert!(bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]).0.is_empty());
        // Another list, another live serial: all again.
        list.reset();
        assert_eq!(bind_local(&mut groups, &list, 1, &set, &[0, 1, 2]), (vec![0, 1, 2], true));
        assert_eq!(bind_local(&mut groups, &list, 2, &set, &[0, 1, 2]), (vec![0, 1, 2], true));
        assert!(bind_local(&mut groups, &list, 2, &set, &[0, 1, 2]).0.is_empty());
    }

    #[test]
    fn a_local_group_s_place_taken_by_another_set_is_not_asked() {
        let set = members(&[(0, false, 10)]);
        let (mut groups, list) = (Groups::default(), List { id: 1, ..List::default() });
        let (h, _) = groups.local(&set, [1, 0]);
        // Another set made at the same place (forced): the old handle is refused.
        groups.local[h.at as usize].serial += 1000;
        let mut todo = Vec::new();
        assert!(groups.ask_local(&list, 1, 0, h, &bits(&[0]), &[], &[], &mut todo).is_none());
        groups.mark_local(h, 0, Use::Read, Stands::List);
        // Its scope (another view heap) is part of the set.
        assert!(!groups.local(&set, [2, 0]).1);
    }

    #[test]
    fn a_local_group_keeps_reads_and_unordered_uses_apart() {
        let set = members(&[(1, true, 5)]);
        let (mut groups, list) = (Groups::default(), List { id: 1, ..List::default() });
        let (h, _) = groups.local(&set, [1, 0]);
        let mut todo = Vec::new();
        assert_eq!(groups.ask_local(&list, 1, 0, h, &bits(&[1]), &[], &[], &mut todo), Some(1));
        groups.mark_local(h, 1, Use::Read, Stands::List);
        assert_eq!(groups.ask_local(&list, 1, 0, h, &bits(&[1]), &bits(&[1]), &[], &mut todo), Some(1));
        groups.mark_local(h, 1, Use::Unordered, Stands::List);
        assert_eq!(groups.ask_local(&list, 1, 0, h, &bits(&[1]), &bits(&[1]), &[], &mut todo), Some(0));
        // Opened locks redo what stood until one opened.
        groups.mark_local(h, 1, Use::Read, Stands::Opening);
        assert_eq!(groups.ask_local(&list, 1, 1, h, &bits(&[1]), &[], &[], &mut todo), Some(1));
    }

    #[test]
    fn sets_empty_by_class() {
        let mut s = Sets::default();
        s.put(1, Stands::Buffers);
        s.put(65, Stands::Textures);
        s.put(2, Stands::List);
        s.put(1, Stands::Textures);
        let mut undone = Vec::new();
        s.empty(Stands::Textures, |k| undone.push(k));
        assert_eq!(undone, vec![1, 65]);
        assert!(!s.has(1) && !s.has(65) && s.has(2));
        s.empty(Stands::Buffers, |_| panic!("moved to textures"));
        s.remove(2);
        assert!(!s.has(2));
    }
}
