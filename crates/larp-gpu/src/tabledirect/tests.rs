//! Offline checks of published lists: no device, no title.

use super::*;
use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};
use larp_shader::emit::{BYTES_IN_HEAP, CONSTANTS_IN_HEAP};

const NULL: u32 = 7;

fn e(k: u32, class: u32) -> u32 {
    k | class << CLASS_SHIFT
}

#[test]
fn each_record_gets_the_word_the_builders_resolver_gives() {
    // Bytes of the fed heap the heap view shows: their place, as `bytes_of` gives it.
    assert_eq!(
        resolve(Facts::Bytes { at: 0x1000, len: 64, place: Some(5) }, NULL),
        Resolved::Fed { word: BYTES_IN_HEAP | 5, at: 0x1000, len: 64, bytes: true }
    );
    // Shown off 16 bytes or with no heap view: a view like any other, the list's to resolve.
    assert_eq!(resolve(Facts::Bytes { at: 0x1008, len: 64, place: None }, NULL), Resolved::Exception);
    // Constants in the fed heap: their place, as `table_constants` gives it.
    assert_eq!(
        resolve(Facts::Constants { address: 0x2000, size: 256, place: Some(9) }, NULL),
        Resolved::Fed { word: CONSTANTS_IN_HEAP | 9, at: 0x2000, len: 256, bytes: false }
    );
    // Constants elsewhere and the null constant view: read through a slot of the list's.
    assert_eq!(resolve(Facts::Constants { address: 0x2000, size: 256, place: None }, NULL), Resolved::Exception);
    assert_eq!(resolve(Facts::Constants { address: 0, size: 0, place: Some(0) }, NULL), Resolved::Exception);
    // No view: the null slot, as `list_entry` gives it.
    assert_eq!(resolve(Facts::Nothing, NULL), Resolved::Word(NULL));
    // A table entry's staged view: its slot, with the work at a use owed.
    assert_eq!(resolve(Facts::Staged { index: 41, carried: false, entry: true }, NULL), Resolved::Need(41));
    // Per-frame memory carried in the record, placed memory: looked at again once live.
    assert_eq!(resolve(Facts::Staged { index: 42, carried: true, entry: false }, NULL), Resolved::Verify(42));
    assert_eq!(resolve(Facts::Staged { index: 43, carried: false, entry: false }, NULL), Resolved::Verify(43));
    // Nothing staged yet, another view: the list's.
    assert_eq!(resolve(Facts::NotStaged, NULL), Resolved::Exception);
    assert_eq!(resolve(Facts::Other, NULL), Resolved::Exception);
}

#[test]
fn one_pass_lays_the_words_and_sorts_what_lists_need() {
    let entries = [e(3, SRV), e(0, UAV), e(1, CBV), e(2, SRV), e(5, SRV), e(9, SRV)];
    let (mut words, mut parts) = (Vec::new(), Parts::default());
    let mut seen = Vec::new();
    // Entry 5 lies past the records in the heap; 9 past the table.
    lay(&entries, 6, 5, NULL, false, &mut words, &mut parts, |entry| {
        seen.push(entry & tablefill::INDEX);
        match entry & tablefill::INDEX {
            3 => Resolved::Need(103),
            0 => Resolved::Need(100),
            1 => Resolved::Fed { word: CONSTANTS_IN_HEAP | 1, at: 16, len: 16, bytes: false },
            2 => Resolved::Fed { word: BYTES_IN_HEAP | 2, at: 32, len: 16, bytes: true },
            _ => Resolved::Exception,
        }
    });
    // Each entry looked at once, none past the heap or the table.
    assert_eq!(seen, [3, 0, 1, 2]);
    assert_eq!(words, [100, CONSTANTS_IN_HEAP | 1, BYTES_IN_HEAP | 2, 103, NULL, NULL]);
    assert_eq!(parts.needs, [(e(0, UAV), 100), (e(3, SRV), 103)]);
    assert_eq!(parts.bytes, [1 << 2]);
    assert_eq!(parts.fed, [(16, 16, false), (32, 16, true)]);
    assert!(parts.exceptions.is_empty() && parts.verify.is_empty());
    // With the fed heap's copy asked once per list: the first alone.
    lay(&entries, 6, 6, NULL, true, &mut words, &mut parts, |entry| match entry & tablefill::INDEX {
        1 | 2 => Resolved::Fed { word: 1, at: 16, len: 16, bytes: false },
        _ => Resolved::Exception,
    });
    assert_eq!(parts.fed.len(), 1);
    assert_eq!(parts.exceptions, [e(3, SRV), e(0, UAV), e(5, SRV)]);
    // An exception's word in the shared list is the null slot: no list reads it so.
    assert_eq!(words[3], NULL);
}

/// A table of records in memory, a word of each standing for the view it names, and the
/// device's copy of descriptors into it, which runs back to front where its ranges overlap.
fn copy_simple(table: &mut [u32], dst: usize, src: usize, n: usize) {
    table.copy_within(src..src + n, dst);
}

#[test]
fn a_list_published_after_copies_shows_each_slot_as_copied_overlap_included() {
    let mut table: Vec<u32> = (0..8).map(|k| 1000 + k).collect();
    // Overlapping, forward and backward.
    copy_simple(&mut table, 2, 0, 4);
    copy_simple(&mut table, 1, 3, 4);
    let mut expect: Vec<u32> = (0..8).map(|k| 1000 + k).collect();
    expect.copy_within(0..4, 2);
    expect.copy_within(3..7, 1);
    assert_eq!(table, expect);
    let entries: Vec<u32> = (0..8).map(|k| e(k, SRV)).collect();
    let (mut words, mut parts) = (Vec::new(), Parts::default());
    lay(&entries, 8, 8, NULL, false, &mut words, &mut parts, |entry| Resolved::Word(table[(entry & tablefill::INDEX) as usize]));
    assert_eq!(words, expect);
}

#[test]
fn an_unchanged_list_is_named_by_every_list_that_binds_it_and_freed_after_the_last() {
    let spans = test_spans(4, 16);
    let mut w = Writer::default();
    let p = test_pub(spans, &mut w, &[1, 2, 3], Parts::default()).unwrap();
    let (a, b) = (Holds::default(), Holds::default());
    // Two command lists bind it, on two threads' recordings: a hold each, no words written.
    for list in [&a, &b] {
        assert!(spans.hold(&p.span));
        list.add(p.span.page());
    }
    assert_eq!(spans.words(&p.span), [1, 2, 3]);
    spans.close(&mut w);
    drop(p);
    // The table's list is replaced; the lists still run.
    assert_eq!(spans.counts().0, 1);
    a.release_to(Some(spans));
    assert_eq!(spans.counts().0, 1);
    b.release_to(Some(spans));
    assert_eq!((spans.counts().0, a.len(), b.len()), (0, 0, 0));
}

#[test]
fn a_table_written_before_replay_gets_a_fresh_list_and_the_one_a_list_named_stands() {
    let spans = test_spans(2, 4);
    let mut w = Writer::default();
    let old = test_pub(spans, &mut w, &[1, 2, 3, 4], Parts::default()).unwrap();
    let list = Holds::default();
    assert!(spans.hold(&old.span));
    list.add(old.span.page());
    // The title writes the table (a persistent one's copy) before the list is replayed: a
    // new list is published, never written over the one named.
    let new = test_pub(spans, &mut w, &[1, 9, 3, 4], Parts::default()).unwrap();
    assert_ne!(new.span, old.span);
    let span = old.span;
    drop(old);
    assert_eq!(spans.words(&span), [1, 2, 3, 4]);
    assert_eq!(spans.words(&new.span), [1, 9, 3, 4]);
    // No page free while both stand: a third list is not published (the bind builds its own).
    assert!(test_pub(spans, &mut w, &[5], Parts::default()).is_none());
    assert_eq!(spans.counts().3, 1);
    // The list finished: its page goes back, and a span of it as it was is refused.
    list.release_to(Some(spans));
    assert!(!spans.hold(&span));
}

#[test]
fn the_same_place_published_again_is_another_list() {
    let spans = test_spans(1, 4);
    let mut w = Writer::default();
    let first = test_pub(spans, &mut w, &[1, 2], Parts::default()).unwrap();
    let span = first.span;
    spans.close(&mut w);
    drop(first);
    let again = test_pub(spans, &mut w, &[1, 2], Parts::default()).unwrap();
    assert_eq!((again.span.offset, again.span.len), (span.offset, span.len));
    assert_ne!(again.span, span);
    assert!(!spans.hold(&span));
    assert!(spans.hold(&again.span));
}

#[test]
fn a_cancelled_or_dropped_list_gives_its_holds_back() {
    let spans = test_spans(2, 8);
    let mut w = Writer::default();
    let p = test_pub(spans, &mut w, &[1; 8], Parts::default()).unwrap();
    {
        let list = Holds::default();
        assert!(spans.hold(&p.span));
        list.add(p.span.page());
        // Reset without a submission (a recording given up).
        list.release_to(Some(spans));
        assert_eq!(list.len(), 0);
        assert!(spans.hold(&p.span));
        list.add(p.span.page());
        list.release_to(Some(spans));
    }
    spans.close(&mut w);
    drop(p);
    assert_eq!(spans.counts().0, 0);
}

#[test]
fn a_full_buffer_publishes_nothing_and_counts_it() {
    let spans = test_spans(1, 4);
    let mut w = Writer::default();
    let held = test_pub(spans, &mut w, &[1, 2, 3, 4], Parts::default()).unwrap();
    assert!(test_pub(spans, &mut w, &[5], Parts::default()).is_none());
    // Longer than a page: never.
    assert!(test_pub(spans, &mut w, &[0; 5], Parts::default()).is_none());
    let (_, _, _, refused) = spans.counts();
    assert_eq!(refused, 1);
    spans.close(&mut w);
    drop(held);
    assert!(test_pub(spans, &mut w, &[5], Parts::default()).is_some());
}

#[test]
fn a_mixed_table_shares_its_words_and_each_list_reads_its_exceptions_in_a_copy_of_its_own() {
    let entries = [e(0, SRV), e(1, CBV), e(2, SRV)];
    let (mut words, mut parts) = (Vec::new(), Parts::default());
    lay(&entries, 3, 3, NULL, false, &mut words, &mut parts, |entry| match entry & tablefill::INDEX {
        1 => Resolved::Exception,
        k => Resolved::Word(200 + k),
    });
    let spans = test_spans(4, 8);
    let mut w = Writer::default();
    let p = test_pub(spans, &mut w, &words, parts).unwrap();
    // Two lists resolve the exception, each to a slot of its own.
    let mut copies = Vec::new();
    for own in [500, 600] {
        let mut mine = p.words.as_deref().unwrap().to_vec();
        for &x in &p.parts.exceptions {
            mine[(x & tablefill::INDEX) as usize] = own;
        }
        let mut lw = Writer::default();
        let span = spans.publish(&mut lw, &mine).unwrap();
        copies.push((span, lw));
    }
    assert_eq!(spans.words(&p.span), [200, NULL, 202]);
    assert_eq!(spans.words(&copies[0].0), [200, 500, 202]);
    assert_eq!(spans.words(&copies[1].0), [200, 600, 202]);
}

#[test]
fn a_lists_work_is_owed_until_done_and_again_when_a_count_it_lasted_until_moves() {
    let mut d = Duties::default();
    let needs = [(e(1, SRV), 11), (e(3, UAV), 13), (e(70, SRV), 170)];
    d.begin((1, 2, 3, 4, 5), 80, (0, 0, 0), &needs);
    let mut todo = Vec::new();
    // The stage names 1 and 2, selects 70.
    let bits = [0b110u64, 0];
    d.todo(&bits, &[70], &mut todo);
    assert_eq!(todo, [(e(1, SRV), 11), (e(70, SRV), 170)]);
    d.done(1, UNTIL_COUNTS);
    d.done(70, UNTIL_OPENING);
    d.todo(&bits, &[70], &mut todo);
    assert!(todo.is_empty());
    // Entry 3 stays owed: the stage does not read it.
    assert!(d.owes());
    d.done(3, FOR_THE_LIST);
    assert!(!d.owes());
    // Bits emptied: what lasted until then is owed again, nothing else.
    d.counts_now((1, 0, 0));
    d.todo(&[!0, !0], &[], &mut todo);
    assert_eq!(todo, [(e(1, SRV), 11)]);
    d.done(1, UNTIL_COUNTS);
    // A lock opened.
    d.counts_now((1, 0, 1));
    d.todo(&[!0, !0], &[], &mut todo);
    assert_eq!(todo, [(e(70, SRV), 170)]);
    // An exception resolved for the list, owed or not.
    d.add(e(5, CBV), 55, false, FOR_THE_LIST);
    d.add(e(6, SRV), 66, true, UNTIL_COUNTS);
    d.todo(&[!0, !0], &[], &mut todo);
    assert_eq!(todo, [(e(6, SRV), 66), (e(70, SRV), 170)]);
}

#[test]
fn graphics_and_compute_binds_keep_their_work_apart() {
    // A table bound by a graphics and by a compute stage of the same list: each root slot
    // keeps its own work, under its own key; done on one is not done on the other.
    let needs = [(e(0, SRV), 10)];
    let (mut graphics, mut compute) = (Duties::default(), Duties::default());
    graphics.begin((9, 1, 1, 0, 1), 1, (0, 0, 0), &needs);
    compute.begin((9, 1, 1, 0, 1), 1, (0, 0, 0), &needs);
    graphics.done(0, FOR_THE_LIST);
    let mut todo = Vec::new();
    graphics.todo(&[1], &[], &mut todo);
    assert!(todo.is_empty());
    compute.todo(&[1], &[], &mut todo);
    assert_eq!(todo, needs);
}

#[test]
fn bytes_a_program_takes_as_a_slot_send_the_table_to_the_builder() {
    let bytes = [0b1010u64];
    // Named, not taken as slots alone: direct.
    assert!(!slot_alone(&bytes, &[0], false, &[0b1010], &[]));
    // Named and taken so.
    assert!(slot_alone(&bytes, &[0b1000], false, &[0b1010], &[]));
    // Every entry taken so, the entry read only by a pick.
    assert!(slot_alone(&bytes, &[], true, &[0], &[1]));
    // Taken so but not read.
    assert!(!slot_alone(&bytes, &[0b1010], false, &[0b0101], &[0]));
}

#[test]
fn a_write_that_lands_between_the_two_reads_is_neither_installed_nor_bound() {
    use std::cell::Cell;
    // The table's count, and a copy under way.
    let mark = Cell::new((4u64, false));
    // A copy lands during the first pass, not the second: the second is taken.
    let passes = Cell::new(0);
    let r = coherent(
        || mark.get(),
        |writes| {
            passes.set(passes.get() + 1);
            if passes.get() == 1 {
                mark.set((5, false));
            }
            Ok(writes)
        },
    );
    assert_eq!((r, passes.get()), (Ok(5), 2));
    // A copy under way at the end of each pass: nothing taken, the bind builds its list.
    let torn = local(C::Torn);
    passes.set(0);
    let r = coherent(
        || mark.get(),
        |writes| {
            passes.set(passes.get() + 1);
            mark.set((writes, true));
            Ok(writes)
        },
    );
    assert_eq!((r, passes.get()), (Err(Why::Written), 1));
    assert_eq!(local(C::Torn) - torn, 2);
    // Under way before: the records are not read at all.
    mark.set((6, true));
    assert_eq!(coherent(|| mark.get(), |_| -> Result<(), Why> { panic!("read while written") }), Err(Why::Written));
}

#[test]
fn a_fill_publishes_nothing_and_holds_nothing_until_its_bind_is_recorded() {
    // The title's thread at a fill: only the note, whatever the switch. A list reset or given up
    // before its stream is recorded never binds the fill, so nothing is published for it.
    set_on(true);
    let layout = [0u8; 64];
    let published = local(C::Published);
    crate::tablefill::filled(0x10_0000, layout.as_ptr() as u64);
    crate::tablefill::forget_note();
    assert_eq!(local(C::Published), published);
    assert!(ARENA.get().is_none_or(|a| a.is_none_or(|a| a.spans.counts().0 == 0)));
    set_on(false);
}

#[derive(Default)]
struct Epochs {
    id: u64,
    refresh: u64,
    textures: u64,
}

impl crate::access::ListEpochs for Epochs {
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

/// A list and state for [`bind`] that counts every call of the builder's resolvers.
struct Mock {
    spans: &'static Spans,
    writer: Writer,
    list: Epochs,
    live: u64,
    groups: crate::access::Groups,
    use_groups: bool,
    /// The read code every read answers with (none: for no later bind).
    answer: Option<u8>,
    looks: u32,
    resolves: u32,
    reads: u32,
    /// The records each call of the builder's resolvers was given, by entry.
    records: Vec<(u32, Option<[u64; 4]>)>,
    /// The entries each read was for.
    read_of: Vec<u32>,
    /// What every resolve answers beside its word (owed, read code); whether every look finds
    /// its slot; the count of locks opened the list's work stands under.
    resolved: (bool, u8),
    verify_ok: bool,
    /// Whether the entry looked at again needs no work of a list.
    settled: bool,
    opened: u64,
}

impl Mock {
    fn new(spans: &'static Spans, use_groups: bool) -> Mock {
        Mock {
            spans,
            writer: Writer::default(),
            list: Epochs { id: 1, ..Epochs::default() },
            live: 1,
            groups: crate::access::Groups::default(),
            use_groups,
            answer: Some(FOR_THE_LIST),
            looks: 0,
            resolves: 0,
            reads: 0,
            records: Vec::new(),
            read_of: Vec::new(),
            resolved: (true, UNTIL_COUNTS),
            verify_ok: true,
            settled: false,
            opened: 0,
        }
    }

    fn calls(&self) -> u32 {
        self.looks + self.resolves + self.reads
    }
}

impl Work for Mock {
    fn hold(&mut self, span: &Span) -> bool {
        self.spans.hold(span)
    }
    fn fed(&mut self, _: u64, _: u32, _: bool) {}
    fn verify(&mut self, entry: u32, _: u32, record: Option<&[u64; 4]>) -> Option<bool> {
        self.looks += 1;
        self.records.push((entry & tablefill::INDEX, record.copied()));
        self.verify_ok.then_some(!self.settled)
    }
    fn resolve(&mut self, entry: u32, _: bool, record: Option<&[u64; 4]>) -> Option<(u32, bool, u8)> {
        self.resolves += 1;
        self.records.push((entry & tablefill::INDEX, record.copied()));
        Some((900, self.resolved.0, self.resolved.1))
    }
    fn copy(&mut self, words: &[u32]) -> Option<u32> {
        self.spans.publish(&mut self.writer, words).map(|s| s.offset)
    }
    fn read(&mut self, entry: u32, _: u32, record: Option<&[u64; 4]>) -> Option<u8> {
        self.reads += 1;
        self.read_of.push(entry & tablefill::INDEX);
        self.records.push((entry & tablefill::INDEX, record.copied()));
        self.answer
    }
    fn groups(&self) -> bool {
        self.use_groups
    }
    fn ask(&mut self, group: &crate::access::AccessGroup, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> u32 {
        self.groups.ask(&self.list, self.live, self.opened, group, reads, writes, picks, todo)
    }
    fn mark(&mut self, group: &crate::access::AccessGroup, k: u32, used: crate::access::Use, stands: crate::access::Stands) {
        self.groups.mark(group, k, used, stands);
    }
    fn local(&mut self, members: &[crate::access::LocalMember], scope: [u64; 2]) -> (crate::access::Local, bool) {
        self.groups.local(members, scope)
    }
    fn ask_local(&mut self, group: crate::access::Local, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> Option<u32> {
        self.groups.ask_local(&self.list, self.live, self.opened, group, reads, writes, picks, todo)
    }
    fn mark_local(&mut self, group: crate::access::Local, k: u32, used: crate::access::Use, stands: crate::access::Stands) {
        self.groups.mark_local(group, k, used, stands);
    }
    fn seed(&mut self, group: &crate::access::AccessGroup, k: u32, stands: crate::access::Stands) {
        self.groups.seed(&self.list, self.live, self.opened, group, k, stands);
    }
    fn seed_local(&mut self, group: crate::access::Local, k: u32, stands: crate::access::Stands) {
        self.groups.seed_local(&self.list, self.live, self.opened, group, k, stands);
    }
}

/// A published list of 4 entries: 0 needs a list's work, 1 is an exception, 2 is looked at
/// again, 3 an unordered view needing work; with its access group.
fn mixed(spans: &'static Spans) -> Pub {
    let parts = Parts {
        needs: vec![(e(0, SRV), 10), (e(3, UAV), 13)],
        verify: vec![(e(2, SRV), 12)],
        exceptions: vec![e(1, CBV)],
        bytes: vec![0],
        fed: vec![(0x40, 16, false)],
    };
    let mut w = Writer::default();
    let mut p = test_pub(spans, &mut w, &[10, NULL, 12, 13], parts).unwrap();
    p.group = Some(group_of(&p.parts));
    spans.close(&mut w);
    p
}

/// `mixed` as a transient table's fill: no shared group (a list-local one at the bind).
fn transient(spans: &'static Spans) -> Pub {
    let mut p = mixed(spans);
    (p.layout, p.group) = (1, group_for(&p.parts, false, true));
    assert!(p.group.is_none());
    p
}

/// `transient`, its exception resolved at publication for the list `at` names as the mock's
/// resolver gives it, and the span written whole.
fn completed(spans: &'static Spans, m: &mut Mock, at: ((u64, u64, u64, usize), (u64, u64, u64))) -> Pub {
    let base = transient(spans);
    let mut words = base.words.as_deref().unwrap().to_vec();
    let done = complete(&base.parts.exceptions, &mut words, |e| m.resolve(e, true, None)).unwrap();
    let mut w = Writer::default();
    let mut p = test_pub(spans, &mut w, &words, std::mem::take(&mut transient(spans).parts)).unwrap();
    spans.close(&mut w);
    (p.layout, p.completed, p.completed_at) = (1, done, Some(at));
    p
}

#[test]
fn a_table_with_no_member_has_no_group_and_makes_nothing() {
    let (made, none, groups) = (crate::access::made_here(), local(C::NoGroup), local(C::GroupsMade));
    let empty = Parts::default();
    assert!(group_for(&empty, true, true).is_none());
    assert!(group_for(&empty, false, true).is_none());
    assert_eq!(local(C::NoGroup) - none, 2);
    // Nothing made, no index taken (no lock), no allocation of a group.
    assert_eq!(crate::access::made_here(), made);
    // A transient table's members make no shared group either; a persistent one's does.
    let spans = test_spans(8, 16);
    let p = mixed(spans);
    let before = crate::access::made_here();
    assert!(group_for(&p.parts, false, true).is_none());
    assert_eq!(crate::access::made_here(), before);
    assert!(group_for(&p.parts, true, true).is_some());
    assert_eq!((crate::access::made_here() - before, local(C::GroupsMade) - groups), (1, 1));
    // With groups off: none, nothing counted.
    assert!(group_for(&p.parts, true, false).is_none());
    // A bind of a list with no member: no ask, nothing done.
    let mut w = Writer::default();
    let q = test_pub(spans, &mut w, &[NULL, NULL], Parts::default()).unwrap();
    spans.close(&mut w);
    let mut m = Mock::new(spans, true);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let asks = (local(C::AsksIdle), local(C::AsksWork), local(C::LocalMiss));
    let reading = Reading { bits: &[0b11], writes: &[0], picks: &[] };
    assert_eq!(bind(&mut m, &q, &mut d, key(&q, 1), (0, 0, 0), reading, &mut scratch), Ok(q.span.offset));
    assert_eq!((local(C::AsksIdle), local(C::AsksWork), local(C::LocalMiss)), asks);
    assert_eq!(m.calls(), 0);
}

#[test]
fn equivalent_transient_fills_in_one_list_do_their_members_work_once() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, true);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let fill = |m: &mut Mock| {
        let p = transient(spans);
        let (mut d, mut scratch) = (Duties::default(), Scratch::default());
        let reads = m.reads;
        bind(m, &p, &mut d, key(&p, m.list.id), (0, 0, 0), reading, &mut scratch).unwrap();
        m.reads - reads
    };
    let (hit, miss) = (local(C::LocalHit), local(C::LocalMiss));
    assert_eq!(fill(&mut m), 4);
    // A second fill with the same members as bound (entries and words): found, no read.
    assert_eq!(fill(&mut m), 0);
    assert_eq!((local(C::LocalHit) - hit, local(C::LocalMiss) - miss), (1, 1));
    // What the work stood until moves between them: again.
    m.answer = Some(READ_TEXTURES);
    m.list.id = 2;
    assert_eq!(fill(&mut m), 4);
    m.list.textures += 1;
    assert_eq!(fill(&mut m), 4);
    assert_eq!(fill(&mut m), 0);
    m.answer = Some(UNTIL_COUNTS);
    m.list.id = 3;
    assert_eq!(fill(&mut m), 4);
    m.list.refresh += 1;
    assert_eq!(fill(&mut m), 4);
    // Another live serial, another list.
    m.live = 2;
    assert_eq!(fill(&mut m), 4);
    assert_eq!(fill(&mut m), 0);
    m.list.id = 4;
    assert_eq!(fill(&mut m), 4);
}

#[test]
fn a_transient_fill_with_another_word_is_another_group() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, true);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let p = transient(spans);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    let mut q = transient(spans);
    q.parts.needs[0].1 = 99;
    let (mut d, reads) = (Duties::default(), m.reads);
    bind(&mut m, &q, &mut d, key(&q, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(m.reads - reads, 4);
}

#[test]
fn a_span_completed_at_publication_is_the_copy_a_list_would_make() {
    let spans = test_spans(16, 16);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    // As before: each list resolves the exception into a copy of its own.
    let mut m = Mock::new(spans, true);
    let p = transient(spans);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let copied = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    let copy = spans.words_from(copied, 4).to_vec();
    let entries = d.entries.clone();
    // Completed at publication for list 1: the span is those words.
    let mut m = Mock::new(spans, true);
    let c = completed(spans, &mut m, ((1, 1, 0, 0), (0, 0, 0)));
    assert_eq!(spans.words(&c.span), copy.as_slice());
    let resolves = m.resolves;
    let (copies, own) = (local(C::Copies), local(C::Exceptions));
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let at = bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    // Bound where it lies: no resolve, no copy; the same entries and words.
    assert_eq!(at, c.span.offset);
    assert_eq!((m.resolves, local(C::Copies) - copies, local(C::Exceptions) - own), (resolves, 0, 0));
    assert_eq!(d.entries, entries);
    // Another list resolves it for itself, into a copy.
    m.list.id = 2;
    let mut d = Duties::default();
    let other = bind(&mut m, &c, &mut d, key(&c, 2), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_ne!(other, c.span.offset);
    assert_eq!((m.resolves - resolves, local(C::Copies) - copies, local(C::Exceptions) - own), (1, 1, 1));
    assert_eq!(spans.words_from(other, 4), copy.as_slice());
}

#[test]
fn a_completed_exception_s_work_is_owed_again_once_a_count_moved() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, false);
    let mut c = completed(spans, &mut m, ((1, 1, 0, 0), (0, 0, 0)));
    // Resolved with its work done, standing until the counts move.
    c.completed[0].2 = false;
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reads = m.reads;
    bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    // Under the counts it was resolved under: the needs and the entry looked at again.
    assert_eq!(m.reads - reads, 3);
    let mut d = Duties::default();
    let reads = m.reads;
    bind(&mut m, &c, &mut d, key(&c, 1), (1, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(m.reads - reads, 4);
}

#[test]
fn completion_resolves_nothing_into_the_words_unless_every_exception_resolves() {
    let mut words = vec![1, 2, 3];
    let es = [e(0, SRV), e(2, CBV)];
    assert!(complete(&es, &mut words, |e| (e & tablefill::INDEX == 0).then_some((50, false, 0))).is_none());
    assert_eq!(words, [1, 2, 3]);
    let done = complete(&es, &mut words, |e| Some((50 + (e & tablefill::INDEX), true, 3))).unwrap();
    assert_eq!(words, [50, 2, 52]);
    assert_eq!(&*done, &[(es[0], 50, true, 3), (es[1], 52, true, 3)]);
}

const ALL: [u64; 1] = [0b1111];

fn key(p: &Pub, list: u64) -> (u64, u64, u64, u64, usize) {
    (p.id, list, 1, 0, 0)
}

#[test]
fn a_second_bind_of_a_published_list_with_its_group_done_calls_no_resolver() {
    let spans = test_spans(8, 16);
    let p = mixed(spans);
    let mut m = Mock::new(spans, true);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let first = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    // The first bind in the list: the entry looked at again, the exception resolved into a
    // copy of the list's own, each member's work done once.
    assert_eq!((m.looks, m.resolves, m.reads), (1, 1, 4));
    assert_ne!(first, p.span.offset);
    assert_eq!(spans.words_from(first, 4), [10, 900, 12, 13]);
    assert_eq!(spans.words(&p.span), [10, NULL, 12, 13]);
    let before = m.calls();
    let idle = local(C::AsksIdle);
    for _ in 0..3 {
        assert_eq!(bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch), Ok(first));
    }
    // Later binds: one ask with nothing to do, no look, no resolver, no read.
    assert_eq!(m.calls(), before);
    assert_eq!(local(C::AsksIdle) - idle, 3);
    // The plan writes the unordered entry: that use's work is owed once more, then stands.
    let writing = Reading { bits: &ALL, writes: &[0b1000], picks: &[] };
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), writing, &mut scratch).unwrap();
    assert_eq!(m.calls(), before + 1);
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), writing, &mut scratch).unwrap();
    assert_eq!(m.calls(), before + 1);
    // Another host list: all again.
    m.list.id = 2;
    bind(&mut m, &p, &mut d, key(&p, 2), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!((m.looks, m.resolves), (2, 2));
}

#[test]
fn a_transient_table_s_settled_entry_is_no_member_and_is_asked_about_at_no_bind() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, true);
    // (As a use with no lasting answer was: read at every bind.)
    m.answer = None;
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let p = transient(spans);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    m.settled = true;
    for _ in 0..3 {
        bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    assert_eq!((m.looks, reads_of(&m, 2, 0)), (1, 0));
    assert!(d.entry(2).is_none());
    // The table bound again after a view there moved: published again, another list, whose
    // entry is looked at once more and now asks something of the list.
    let mut q = transient(spans);
    q.parts.verify[0].1 = 55;
    m.settled = false;
    let mut d = Duties::default();
    for _ in 0..3 {
        bind(&mut m, &q, &mut d, key(&q, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    assert_eq!((m.looks, reads_of(&m, 2, 0)), (2, 3));
    // A slot found moved at the look is resolved by the list, settled before or not.
    (m.verify_ok, m.settled) = (false, true);
    let p = transient(spans);
    let (mut d, resolves) = (Duties::default(), m.resolves);
    let at = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(m.resolves - resolves, 2);
    assert_eq!(spans.words_from(at, 4)[2], 900);
    assert!(d.entry(2).is_some());
}

#[test]
fn a_shared_group_marks_its_settled_entry_once_for_the_list() {
    let spans = test_spans(16, 16);
    let p = mixed(spans);
    let mut m = Mock::new(spans, true);
    m.settled = true;
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let idle = local(C::AsksIdle);
    for _ in 0..3 {
        bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    // (Its member stays in the group: with no entry of the list's it would be named by every ask.)
    assert_eq!(reads_of(&m, 2, 0), 1);
    assert_eq!(local(C::AsksIdle) - idle, 2);
}

#[test]
fn work_that_stands_for_no_later_bind_is_done_at_every_bind_and_counted() {
    let spans = test_spans(8, 16);
    let p = mixed(spans);
    let mut m = Mock::new(spans, true);
    m.answer = None;
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reading = Reading { bits: &ALL, writes: &[0b1000], picks: &[] };
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    let (reads, every) = (m.reads, local(C::EveryBind));
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(m.reads - reads, 4);
    assert_eq!(local(C::EveryBind) - every, 4);
    assert_eq!(m.resolves, 1);
}

#[test]
fn without_groups_a_repeated_bind_with_nothing_owed_calls_no_resolver() {
    let spans = test_spans(8, 16);
    let p = mixed(spans);
    let mut m = Mock::new(spans, false);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    // The exception resolved owed: read at this bind too.
    let before = m.calls();
    for _ in 0..3 {
        bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    assert_eq!(m.calls(), before);
}

#[test]
fn a_compute_bind_takes_the_same_path_as_a_graphics_one() {
    // `crate::draw`'s `stage_lists` binds both through `direct_table`, the root slot's tables
    // by `compute`; the bind itself is this one function: the same calls, the same words.
    let spans = test_spans(8, 16);
    let p = mixed(spans);
    let reading = Reading { bits: &ALL, writes: &[0b1000], picks: &[] };
    let mut runs = Vec::new();
    for _compute in [false, true] {
        let mut m = Mock::new(spans, true);
        let (mut d, mut scratch) = (Duties::default(), Scratch::default());
        let at = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
        let again = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
        runs.push((spans.words_from(at, 4).to_vec(), at == again, m.looks, m.resolves, m.reads));
    }
    assert_eq!(runs[0], runs[1]);
}

/// A persistent table's list as `mixed` lays it out, read under count `writes`, with the
/// records of its entries with work: entry `k`'s record is `[seed + k; 4]`.
fn persistent_list(spans: &'static Spans, writes: u64, seed: u64) -> Pub {
    let mut p = mixed(spans);
    p.writes = writes;
    p.records = (0..4u32).map(|k| (k, [seed + u64::from(k); 4])).collect();
    p
}

#[test]
fn a_warmed_list_is_not_current_while_a_copy_into_its_table_is_under_way_or_after_it() {
    let spans = test_spans(8, 16);
    let p = persistent_list(spans, 4, 100);
    // (a) The state's own hit and (b) the published one another list finds: both select by
    // `Pub::current` under the table's mark whole.
    assert!(p.current((4, false), 0, 0, 0));
    // A copy has begun (its guard taken, the bytes changing), its count not moved yet.
    assert!(!p.current((4, true), 0, 0, 0));
    // The copy done (`written`): another count.
    assert!(!p.current((5, false), 0, 0, 0));
    // Nor under another count of moved slots, at another table or heap.
    assert!(!p.current((4, false), 1, 0, 0) && !p.current((4, false), 0, 8, 0) && !p.current((4, false), 0, 0, 8));
}

#[test]
fn a_copy_that_begins_after_selection_changes_nothing_the_bind_does() {
    // (c) Selected under the mark; the table's bytes then change under a copy (nothing the
    // bind reads: the mock has no table). Every look, resolve and read is given the record the
    // list was made from, and the words bound are the list's.
    let spans = test_spans(8, 16);
    let p = persistent_list(spans, 4, 100);
    let mut m = Mock::new(spans, true);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reading = Reading { bits: &ALL, writes: &[0b1000], picks: &[] };
    let at = bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert!(!m.records.is_empty());
    for &(k, record) in &m.records {
        assert_eq!(record, Some([100 + u64::from(k); 4]), "entry {k}");
    }
    assert_eq!(spans.words_from(at, 4), [10, 900, 12, 13]);
    // (e) Repeated, completed: no resolver called, no record read.
    let seen = m.records.len();
    bind(&mut m, &p, &mut d, key(&p, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(m.records.len(), seen);
}

#[test]
fn after_the_copy_the_next_bind_takes_a_list_published_from_the_new_records() {
    // (d) The copy's count moved: the warmed list is not current, one published coherently
    // from the records now is, and its work reads those.
    let spans = test_spans(8, 16);
    let old = persistent_list(spans, 4, 100);
    let mark = (5, false);
    assert!(!old.current(mark, 0, 0, 0));
    let new = coherent(|| mark, |writes| Ok(persistent_list(spans, writes, 200))).unwrap();
    assert!(new.current(mark, 0, 0, 0));
    let mut m = Mock::new(spans, true);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    bind(&mut m, &new, &mut d, key(&new, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    for &(k, record) in &m.records {
        assert_eq!(record, Some([200 + u64::from(k); 4]), "entry {k}");
    }
}

/// Reads of entry `k` the mock was asked for since `from`.
fn reads_of(m: &Mock, k: u32, from: usize) -> usize {
    m.read_of[from..].iter().filter(|&&r| r == k).count()
}

/// With groups: `completed` for list 1 under counts (0, 0, 0), its exception (entry 1, a
/// constant view) resolved with its work done standing `code`.
fn completed_done(spans: &'static Spans, m: &mut Mock, code: u8) -> Pub {
    let mut c = completed(spans, m, ((1, 1, 0, 0), (0, 0, 0)));
    (c.completed[0].2, c.completed[0].3) = (false, code);
    c
}

#[test]
fn a_completed_exception_is_not_read_again_by_its_list_s_group() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, true);
    let c = completed_done(spans, &mut m, FOR_THE_LIST);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let from = m.read_of.len();
    bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    // The first bind after publication: the other members, not the exception.
    assert_eq!(reads_of(&m, 1, from), 0);
    assert_eq!(m.read_of.len() - from, 3);
    let from = m.read_of.len();
    for _ in 0..3 {
        bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    assert_eq!(m.read_of.len() - from, 0);
}

#[test]
fn a_completed_unordered_exception_written_by_the_plan_is_still_worked() {
    let spans = test_spans(16, 16);
    let mut m = Mock::new(spans, true);
    let mut c = completed_done(spans, &mut m, FOR_THE_LIST);
    (c.parts.exceptions[0], c.completed[0].0) = (e(1, UAV), e(1, UAV));
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    // Read only: done at publication.
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    let from = m.read_of.len();
    bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(reads_of(&m, 1, from), 0);
    // Written: a read never stands for an unordered use; worked once, then it stands.
    let writing = Reading { bits: &ALL, writes: &[0b10], picks: &[] };
    let from = m.read_of.len();
    bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), writing, &mut scratch).unwrap();
    bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), writing, &mut scratch).unwrap();
    assert_eq!(reads_of(&m, 1, from), 1);
}

#[test]
fn a_completed_exception_is_worked_again_when_what_it_stood_under_moves() {
    let spans = test_spans(16, 16);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    // `moves` between the first bind and the next; the exception's reads at the next.
    let again = |code: u8, moves: &dyn Fn(&mut Mock)| {
        let mut m = Mock::new(spans, true);
        let c = completed_done(spans, &mut m, code);
        let (mut d, mut scratch) = (Duties::default(), Scratch::default());
        bind(&mut m, &c, &mut d, key(&c, 1), (0, 0, 0), reading, &mut scratch).unwrap();
        moves(&mut m);
        let from = m.read_of.len();
        let list = m.list.id;
        bind(&mut m, &c, &mut d, key(&c, list), (0, 0, 0), reading, &mut scratch).unwrap();
        reads_of(&m, 1, from)
    };
    assert_eq!(again(FOR_THE_LIST, &|_| {}), 0);
    assert_eq!(again(READ_TEXTURES, &|m| m.list.textures += 1), 1);
    assert_eq!(again(UNTIL_COUNTS, &|m| m.list.refresh += 1), 1);
    assert_eq!(again(FOR_THE_LIST, &|m| m.live = 2), 1);
    assert_eq!(again(FOR_THE_LIST, &|m| m.list.id = 2), 1);
    // A count that moved between publication and the list's first bind: owed, not taken.
    let mut m = Mock::new(spans, true);
    let c = completed_done(spans, &mut m, FOR_THE_LIST);
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let from = m.read_of.len();
    bind(&mut m, &c, &mut d, key(&c, 1), (1, 0, 0), reading, &mut scratch).unwrap();
    assert_eq!(reads_of(&m, 1, from), 1);
}

/// A first bind of `p` by list `list` and three more: reads of entry `k` at the first and at
/// the repeats, and resolves at the first.
fn per_list_reads(m: &mut Mock, p: &Pub, list: u64, k: u32, reading: Reading<'_>) -> (usize, usize, u32) {
    m.list.id = list;
    let (mut d, mut scratch) = (Duties::default(), Scratch::default());
    let (from, resolves) = (m.read_of.len(), m.resolves);
    bind(m, p, &mut d, key(p, list), (0, 0, 0), reading, &mut scratch).unwrap();
    let (first, resolved, again) = (reads_of(m, k, from), m.resolves - resolves, m.read_of.len());
    for _ in 0..3 {
        bind(m, p, &mut d, key(p, list), (0, 0, 0), reading, &mut scratch).unwrap();
    }
    (first, reads_of(m, k, again), resolved)
}

#[test]
fn a_list_s_own_exception_resolved_with_its_work_done_is_not_read_again() {
    let spans = test_spans(16, 16);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    // A transient span completed for list 1, bound by list 2: list 2 resolves the exception.
    let mut m = Mock::new(spans, true);
    m.resolved = (false, FOR_THE_LIST);
    let c = completed_done(spans, &mut m, FOR_THE_LIST);
    assert_eq!(per_list_reads(&mut m, &c, 2, 1, reading), (0, 0, 1));
    // A persistent table's: every list resolves it, from the records the span kept.
    let p = persistent_list(spans, 4, 100);
    let mut m = Mock::new(spans, true);
    m.resolved = (false, FOR_THE_LIST);
    assert_eq!(per_list_reads(&mut m, &p, 1, 1, reading), (0, 0, 1));
    assert!(!m.records.is_empty());
    for &(k, record) in &m.records {
        assert_eq!(record, Some([100 + u64::from(k); 4]), "entry {k}");
    }
    // Another list of the persistent table: its own resolve, still no second read.
    assert_eq!(per_list_reads(&mut m, &p, 2, 1, reading), (0, 0, 1));
}

#[test]
fn a_list_s_own_exception_whose_work_stands_for_no_bind_or_is_written_is_still_read() {
    let spans = test_spans(16, 16);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    // Owed as resolved (work that needs the bind's read: a view whose making noted something).
    let mut m = Mock::new(spans, true);
    let p = transient(spans);
    assert_eq!(per_list_reads(&mut m, &p, 2, 1, reading), (1, 0, 1));
    // An unordered view the plan writes: a read's work never stands for it.
    let mut m = Mock::new(spans, true);
    m.resolved = (false, FOR_THE_LIST);
    let mut p = transient(spans);
    p.parts.exceptions[0] = e(1, UAV);
    let writing = Reading { bits: &ALL, writes: &[0b10], picks: &[] };
    assert_eq!(per_list_reads(&mut m, &p, 2, 1, writing), (1, 0, 1));
    // An entry looked at again and found moved (placed memory, a carried view): resolved,
    // and read as before.
    let mut m = Mock::new(spans, true);
    m.resolved = (false, FOR_THE_LIST);
    m.verify_ok = false;
    let p = transient(spans);
    assert_eq!(per_list_reads(&mut m, &p, 2, 2, reading), (1, 0, 2));
    assert_eq!(per_list_reads(&mut m, &p, 3, 1, reading).0, 0);
}

#[test]
fn a_list_s_own_exception_is_read_again_when_what_it_stood_under_moves() {
    let spans = test_spans(64, 16);
    let reading = Reading { bits: &ALL, writes: &[0], picks: &[] };
    // `moves` between the first bind and the next; the exception's work at the next.
    let again = |persistent: bool, code: u8, moves: &dyn Fn(&mut Mock)| {
        let mut m = Mock::new(spans, true);
        m.resolved = (false, code);
        let p = if persistent { persistent_list(spans, 4, 100) } else { transient(spans) };
        let (mut d, mut scratch) = (Duties::default(), Scratch::default());
        m.list.id = 2;
        bind(&mut m, &p, &mut d, key(&p, 2), (0, 0, 0), reading, &mut scratch).unwrap();
        moves(&mut m);
        let (from, list, resolves) = (m.read_of.len(), m.list.id, m.resolves);
        bind(&mut m, &p, &mut d, key(&p, list), (0, 0, 0), reading, &mut scratch).unwrap();
        // (Worked again: read, or resolved by a list of its own.)
        reads_of(&m, 1, from) + (m.resolves - resolves) as usize
    };
    for persistent in [false, true] {
        assert_eq!(again(persistent, FOR_THE_LIST, &|_| {}), 0);
        assert_eq!(again(persistent, READ_TEXTURES, &|m| m.list.textures += 1), 1);
        assert_eq!(again(persistent, UNTIL_COUNTS, &|m| m.list.refresh += 1), 1);
        assert_eq!(again(persistent, UNTIL_OPENING, &|m| m.opened += 1), 1);
        assert_eq!(again(persistent, FOR_THE_LIST, &|m| m.live = 2), 1);
        assert_eq!(again(persistent, FOR_THE_LIST, &|m| m.list.id = 3), 1);
    }
}

/// A [`Mock`] whose looks and reads are the staged views' own, for the benchmark below: a look
/// is `published`'s, a read `read_entry`'s way to a view whose use has no lasting answer.
/// `settles`: whether what the slot's word says of its view's uses is taken.
struct Staged<'a> {
    m: Mock,
    live: &'a crate::descriptor::stage::Live,
    records: &'a [crate::descriptor::Record],
    settles: bool,
}

impl Work for Staged<'_> {
    fn hold(&mut self, _: &Span) -> bool {
        true
    }
    fn fed(&mut self, _: u64, _: u32, _: bool) {}
    fn verify(&mut self, entry: u32, word: u32, _: Option<&[u64; 4]>) -> Option<bool> {
        let r = &self.records[(entry & tablefill::INDEX) as usize];
        crate::descriptor::stage::published(r, self.live, 1).filter(|s| s.index == word).map(|s| !(self.settles && s.settled))
    }
    fn resolve(&mut self, entry: u32, read: bool, record: Option<&[u64; 4]>) -> Option<(u32, bool, u8)> {
        self.m.resolve(entry, read, record)
    }
    fn copy(&mut self, words: &[u32]) -> Option<u32> {
        self.m.copy(words)
    }
    fn read(&mut self, entry: u32, word: u32, _: Option<&[u64; 4]>) -> Option<u8> {
        use crate::descriptor::stage;
        let r = &self.records[(entry & tablefill::INDEX) as usize];
        let q = stage::quick(r).filter(|q| q.index == word)?;
        std::hint::black_box(q.texture);
        let taken = stage::find(r, self.live).filter(|t| t.index() == word)?;
        std::hint::black_box(taken.texture().is_some());
        std::hint::black_box(crate::descriptor::stage::of_nothing(taken.view()));
        None
    }
    fn groups(&self) -> bool {
        true
    }
    fn ask(&mut self, group: &crate::access::AccessGroup, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> u32 {
        self.m.ask(group, reads, writes, picks, todo)
    }
    fn mark(&mut self, group: &crate::access::AccessGroup, k: u32, used: crate::access::Use, stands: crate::access::Stands) {
        self.m.mark(group, k, used, stands);
    }
    fn local(&mut self, members: &[crate::access::LocalMember], scope: [u64; 2]) -> (crate::access::Local, bool) {
        self.m.local(members, scope)
    }
    fn ask_local(&mut self, group: crate::access::Local, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> Option<u32> {
        self.m.ask_local(group, reads, writes, picks, todo)
    }
    fn mark_local(&mut self, group: crate::access::Local, k: u32, used: crate::access::Use, stands: crate::access::Stands) {
        self.m.mark_local(group, k, used, stands);
    }
    fn seed(&mut self, group: &crate::access::AccessGroup, k: u32, stands: crate::access::Stands) {
        self.m.seed(group, k, stands);
    }
    fn seed_local(&mut self, group: crate::access::Local, k: u32, stands: crate::access::Stands) {
        self.m.seed_local(group, k, stands);
    }
}

/// What a use of a settled view costs at a bind, asked about as before and not: transient
/// tables of three such views (each table's its own), each bound five times in its list. A lower
/// bound for the old way: `readable`'s own steps are left out.
#[test]
#[ignore = "manual release benchmark, with nothing else running"]
fn benchmark_settled_uses() {
    use crate::descriptor::stage::{self, tests as staged};
    const TABLES: usize = 2000;
    const BINDS: usize = 5;
    let place = 0x7a90_0000_0000;
    let records: Vec<_> = (0..TABLES as u32 * 3)
        .map(|k| {
            let at = place + u64::from(k) * 0x1_0000;
            let r = staged::placed_record(0x9_0000 + k, at);
            staged::stage_placed(&r, at, 1000 + k);
            r
        })
        .collect();
    let spans = test_spans(4096, 2048);
    let mut w = Writer::default();
    let tables: Vec<Pub> = (0..TABLES as u32)
        .map(|t| {
            let words = [1000 + t * 3, 1001 + t * 3, 1002 + t * 3];
            let verify = (0..3).map(|k| (e(k, SRV), words[k as usize])).collect();
            let mut p = test_pub(spans, &mut w, &words, Parts { verify, bytes: vec![0], ..Parts::default() }).unwrap();
            p.layout = 1;
            p
        })
        .collect();
    let mut live = stage::Live::default();
    live.begin();
    let reading = Reading { bits: &[0b111], writes: &[0], picks: &[] };
    let mut best = [f64::MAX; 2];
    for round in 0..40 {
        for settles in [false, true] {
            let mut work = Staged { m: Mock::new(spans, true), live: &live, records: &[], settles };
            work.m.list.id = 1000 + round;
            let (mut d, mut scratch) = (Duties::default(), Scratch::default());
            let at = std::time::Instant::now();
            for (t, p) in tables.iter().enumerate() {
                work.records = &records[t * 3..t * 3 + 3];
                for _ in 0..BINDS {
                    bind(&mut work, p, &mut d, key(p, 1000 + round), (0, 0, 0), reading, &mut scratch).unwrap();
                }
            }
            let ns = at.elapsed().as_nanos() as f64 / (TABLES * BINDS * 3) as f64;
            best[usize::from(settles)] = best[usize::from(settles)].min(ns);
        }
    }
    println!("a settled view's use, ns: asked about at every bind {:.1}, told by its slot's word {:.1}", best[0], best[1]);
    assert!(best[1] < best[0]);
}
