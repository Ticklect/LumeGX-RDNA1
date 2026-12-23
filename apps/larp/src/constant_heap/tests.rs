use super::*;

const MIB: usize = 1 << 20;

#[test]
fn a_run_is_given_once_and_again_after_it_comes_back() {
    let mut units = Units::new(0x10_0000, 1000 * UNIT);
    let blocks: Vec<usize> = (0..10).map(|_| units.take(100).unwrap()).collect();
    assert_eq!(blocks, (0..10).map(|i| 0x10_0000 + i * 100 * UNIT).collect::<Vec<_>>());
    assert_eq!(units.take(1), None, "full");
    units.give_back(blocks[3], 100);
    units.give_back(blocks[4], 60);
    assert_eq!(units.take(161), None);
    assert_eq!(units.take(160), Some(blocks[3]), "two blocks' room as one run");
    units.give_back(blocks[9], 100);
    units.give_back(blocks[9], 100);
    assert_eq!((units.in_use, units.most), (900, 1000), "a unit given back twice counts once");
    assert_eq!(units.take(0), None);
    assert_eq!(units.take(1001), None);
    assert!(units.holds(0x10_0000) && units.holds(0x10_0000 + 999 * UNIT));
    assert!(!units.holds(0x10_0000 - 1) && !units.holds(0x10_0000 + 1000 * UNIT));
}

/// Against a plain list of flags, over sizes that cross the words' borders.
#[test]
fn runs_are_free_and_found_wherever_there_is_one() {
    let mut units = Units::new(0, 1500 * UNIT);
    let mut flags = vec![false; 1500];
    let mut held: Vec<(usize, usize)> = Vec::new();
    let mut seed = 1u32;
    let mut random = |below: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % below
    };
    let mut refused = 0;
    for _ in 0..20_000 {
        if random(5) < 3 {
            let n = 1 + random(150);
            match units.take(n) {
                Some(block) => {
                    let at = block / UNIT;
                    assert!(flags[at..at + n].iter().all(|f| !f));
                    flags[at..at + n].fill(true);
                    held.push((at, n));
                }
                None => {
                    refused += 1;
                    assert!(!flags.windows(n).any(|w| w.iter().all(|f| !f)), "{n} units were free");
                }
            }
        } else if !held.is_empty() {
            let (at, n) = held.swap_remove(random(held.len()));
            units.give_back(at * UNIT, n);
            flags[at..at + n].fill(false);
        }
    }
    assert!(refused > 100);
    assert_eq!(units.in_use, flags.iter().filter(|f| **f).count());
}

#[test]
fn the_spare_end_of_the_arena() {
    let arena = 0x1000_0000;
    let (heap_end, records) = (arena + 36 * MIB, arena + 36 * MIB);
    let bytes = 40_000 * 48;
    let (start, len) = spare(heap_end, records, bytes, arena, 47 * MIB).unwrap();
    assert!(start >= records + bytes && start.is_multiple_of(64 << 10));
    assert_eq!(start + len, arena + 47 * MIB);
    assert_eq!(len, 9 * MIB + 128 * 1024);
    assert_eq!(spare(heap_end, records, bytes, arena, 38 * MIB), None, "little left");
    assert_eq!(spare(heap_end, records, bytes, arena, 30 * MIB), None);
    assert_eq!(spare(heap_end + 1, records, bytes, arena, 47 * MIB), None, "the records are not behind the heap");
    assert_eq!(spare(heap_end, records, 0, arena, 47 * MIB), None, "not laid out yet");
    assert_eq!(spare(0, 0, 0, 0, 0), None);
}

#[test]
fn a_line_when_it_is_nearly_full_and_once_a_minute() {
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut fill = Fill::new();
    let units = 18 * MIB / UNIT;
    assert_eq!(fill.note(units / 2, units, 0, 0, at(0)), None);
    let line = fill.note(units * 3 / 4, units, 0, 0, at(1)).unwrap();
    assert!(line.contains("13.5 of its 18.0 MB") && line.contains("(75 %)") && !line.contains("overflow"), "{line}");
    assert_eq!(fill.note(units, units, 0, 0, at(30)), None, "within the minute");
    let line = fill.note(units / 2, units, 7, 1, at(61)).unwrap();
    assert!(line.contains("(100 %)") && line.contains("7 blocks put in the overflow, 1 for which"), "{line}");
    assert_eq!(fill.note(units / 2, units, 7, 1, at(170)), None, "that was told");
    assert!(fill.note(units / 2, units, 8, 1, at(171)).unwrap().contains("; 1 blocks"));
    assert_eq!(fill.note(units / 4, units, 8, 1, at(290)), None);
    assert!(fill.note(units / 9, units, 8, 1, at(291)).unwrap().contains("(25 %)"), "said however little it is");
    let mut quiet = Fill::new();
    assert_eq!(quiet.note(9, units, 0, 0, at(5)), None);
    assert_eq!(quiet.note(9, units, 0, 0, at(124)), None);
    assert!(quiet.note(9, units, 0, 0, at(125)).is_some());
}

#[test]
fn the_switch() {
    assert_eq!(asked(None), (true, false));
    assert_eq!(asked(Some("0")), (false, false));
    assert_eq!(asked(Some(" 1 ")), (true, false));
    assert_eq!(asked(Some("test")), (true, true));
}

#[test]
fn bits_are_counted_at_any_alignment() {
    let words: Vec<u32> = (0..99u32).map(|i| i.wrapping_mul(0x9E37_79B9)).collect();
    for from in 0..3 {
        let expected: u32 = words[from..].iter().map(|w| w.count_ones()).sum();
        // SAFETY: the vector's words; every processor the tests run on has it.
        assert_eq!(unsafe { bits_set(words[from..].as_ptr() as usize, words.len() - from) }, expected as usize);
    }
}

/// The title's own allocator, free and once-a-frame release, copied from the
/// player's game file into an image of nothing else, with the hooks placed as in
/// a run. The heap and the arena are memory of the test's.
mod in_the_titles_code {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(at: *mut c_void, len: usize, kind: u32, protect: u32) -> *mut c_void;
    }
    const RESERVE: u32 = 0x2000;
    const COMMIT: u32 = 0x1000;
    const NO_ACCESS: u32 = 1;
    const READ_WRITE_EXECUTE: u32 = 0x40;

    const ALLOC: usize = 0xF_9F00;
    const CURSOR: usize = 0x760_E168;
    const FLIPS: usize = 0x760_E1D0;
    const ENABLED: usize = 0x760_E1E0;
    /// The three lists of blocks given back: capacity, count (u32), entries.
    const LISTS: usize = 0x760_E158 + 0x40 + 8;
    /// The lock's enter and leave, which `release` calls.
    const LOCK: [usize; 2] = [0x4B40, 0x4D9_DAB0];

    /// Where the title writes for unit -1: the word at 0xFFFFFFFF >> 5.
    const PAST_BITMAP: usize = (u32::MAX as usize >> 5) * 4;

    struct Image {
        base: usize,
        arena: Vec<u128>,
        bitmap: &'static [AtomicU64],
        units: usize,
    }

    #[repr(C)]
    struct Block {
        at: usize,
        zero: u64,
    }

    fn put<T>(at: usize, value: T) {
        // SAFETY: the image's committed pages.
        unsafe { (at as *mut T).write(value) }
    }

    impl Image {
        /// `None` without the game's file (`LARP_TITLE_EXE`).
        fn new() -> Option<Image> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(std::env::var_os("LARP_TITLE_EXE")?).ok()?;
            // SAFETY: address space of our own, its pages committed below.
            let base = unsafe { VirtualAlloc(std::ptr::null_mut(), 0x800_0000, RESERVE, NO_ACCESS) } as usize;
            assert_ne!(base, 0);
            let commit = |rva: usize, len: usize| {
                // SAFETY: inside the reservation.
                assert!(!unsafe { VirtualAlloc((base + rva) as *mut c_void, len, COMMIT, READ_WRITE_EXECUTE) }.is_null());
            };
            // `.text` starts at 0x1000 in the image and at 0x400 in the file.
            for (rva, len) in [(ALLOC, 432), (0x4FB_0330, 80), (0x1F7_7EC0, 162)] {
                commit(rva, len);
                let mut code = vec![0u8; len];
                file.seek(SeekFrom::Start((rva - 0x1000 + 0x400) as u64)).unwrap();
                file.read_exact(&mut code).unwrap();
                // SAFETY: just committed.
                unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (base + rva) as *mut u8, len) };
            }
            for rva in LOCK {
                commit(rva, 1);
                put(base + rva, 0xC3u8);
            }
            for rva in [0x760_E158, 0x77A_E2F8, 0x77A_EB08] {
                commit(rva, 0x200);
            }
            // The arena: 2 MiB of heap, the records, then 1 MiB and some.
            let arena = vec![0u128; 4 * MIB / 16];
            let start = arena.as_ptr() as usize;
            let heap = start.next_multiple_of(64 << 10) + MIB / 2;
            let units = 2 * MIB / 16;
            // SAFETY: address space of our own, two parts of it committed, for good.
            let bitmap = unsafe {
                let at = VirtualAlloc(std::ptr::null_mut(), PAST_BITMAP + 4, RESERVE, NO_ACCESS) as usize;
                assert!(at != 0 && !VirtualAlloc(at as *mut c_void, units / 8, COMMIT, READ_WRITE_EXECUTE).is_null());
                assert!(!VirtualAlloc((at + PAST_BITMAP) as *mut c_void, 4, COMMIT, READ_WRITE_EXECUTE).is_null());
                put(at + PAST_BITMAP, u32::MAX);
                std::slice::from_raw_parts(at as *const AtomicU64, units / 64)
            };
            bitmap.iter().for_each(|w| w.store(u64::MAX, Ordering::Relaxed));
            put(base + 0x760_E158, heap);
            put(base + 0x760_E160, 2 * MIB);
            put(base + 0x760_E170, bitmap.as_ptr() as usize);
            put(base + 0x760_E178, (units / 32) as u32);
            put(base + 0x760_E17C, units as u32);
            put(base + CURSOR, 0u32);
            put(base + FLIPS, 3u32);
            put(base + ENABLED, 1u8);
            put(base + 0x77A_E2F8, heap + 2 * MIB);
            put(base + 0x77A_E300, 48_000u32);
            put(base + 0x77A_EB08, start);
            put(base + 0x77A_EB18, 4 * MIB);
            Some(Image { base, arena, bitmap, units })
        }

        fn heap(&self) -> usize {
            // SAFETY: the image's global.
            unsafe { global(self.base + 0x760_E158) }
        }

        fn alloc(&self, bytes: usize) -> usize {
            // SAFETY: the title's allocator, placed whole.
            let alloc: extern "system" fn(*mut Block, usize) -> usize = unsafe { std::mem::transmute(self.base + ALLOC) };
            let mut block = Block { at: 1, zero: 1 };
            let result = alloc(&mut block, bytes);
            assert_eq!((block.at, block.zero), (result, 0), "given as the title gives it");
            block.at
        }

        /// Marks the unit at `at` taken in the title's bitmap.
        fn take_unit(&self, at: usize) {
            let unit = (at - self.heap()) / UNIT;
            let word = self.bitmap.as_ptr() as usize + unit / 64 * 8;
            // SAFETY: a word of the bitmap; one thread runs.
            put(word, unsafe { global::<u64>(word) } & !(1 << (unit % 64)));
        }

        fn free(&self, block: usize, bytes: usize) {
            // SAFETY: the title's free.
            let free: extern "system" fn(usize, usize, usize) = unsafe { std::mem::transmute(self.base + 0x4FB_0330) };
            free(block, bytes, 16);
        }

        /// A flip, `given_back` put in the list of the frame after it.
        fn flip(&self, given_back: &mut [[usize; 4]]) {
            // SAFETY: the image's global and the title's function.
            let release: extern "system" fn() = unsafe {
                let now: u8 = global(self.base + 0x760_E1D8);
                let list = self.base + LISTS + 16 * ((usize::from(now) + 2) % 3);
                put(list, given_back.len() as u32);
                put(list + 4, given_back.len() as u32);
                put(list + 8, given_back.as_mut_ptr() as usize);
                std::mem::transmute(self.base + 0x1F7_7EC0)
            };
            release();
        }

        fn free_units(&self) -> usize {
            // SAFETY: the bitmap's words.
            unsafe { bits_set(self.bitmap.as_ptr() as usize, self.bitmap.len() * 2) }
        }

        fn in_heap(&self, block: usize) -> bool {
            block.wrapping_sub(self.heap()) < 2 * MIB
        }

        fn in_spare(&self, block: usize, bytes: usize) -> bool {
            let records_end = self.heap() + 2 * MIB + 48_000;
            block >= records_end && block + bytes <= self.arena.as_ptr() as usize + 4 * MIB
        }
    }

    fn sizes(seed: usize) -> usize {
        16 + (seed * 37 % 90) * 16
    }

    #[test]
    fn the_title_never_leaves_its_memory() {
        let Some(image) = Image::new() else {
            eprintln!("LARP_TITLE_EXE names no executable: the title's code is not run");
            return;
        };
        let hooks = larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3).unwrap();
        let t = hooks.constant_heap.unwrap();
        let records = hooks.heap_events.as_ref().unwrap().record_pool.room;

        // What the title does by itself with no room: the 16 bytes before the heap, every unit
        // marked taken, and a write 512 MiB past the bitmap (memory put there for it here).
        image.alloc(2 * MIB - 32);
        assert_eq!(image.alloc(64), image.heap() - 16);
        assert_eq!(image.free_units(), 1, "the last unit's bit alone is left");
        // SAFETY: the page put there.
        assert_eq!(unsafe { global::<u32>(image.bitmap.as_ptr() as usize + PAST_BITMAP) }, 0x7FFF_FFFF);
        image.free(image.heap(), 2 * MIB);
        put(image.base + CURSOR, 0u32);

        // The title's own path, before the hooks and with them: the same blocks.
        let plain: Vec<usize> = (0..500).map(|i| image.alloc(sizes(i))).collect();
        plain.iter().enumerate().for_each(|(i, &b)| image.free(b, sizes(i)));
        assert_eq!(image.free_units(), image.units);
        put(image.base + CURSOR, 0u32);
        // SAFETY: the table's own code, copied above; nothing runs it now.
        unsafe { place(&t, records, image.base, true) }.unwrap();
        let hooked: Vec<usize> = (0..500).map(|i| image.alloc(sizes(i))).collect();
        assert_eq!(plain, hooked);
        assert_eq!(GIVEN.load(Ordering::Relaxed), 0);
        hooked.iter().enumerate().for_each(|(i, &b)| image.free(b, sizes(i)));
        assert_eq!(image.free_units(), image.units);

        // Full, from the start on so that no hole is left. The title never finds a run that ends at
        // the heap's end, so its last unit stays free; it is taken here, for the allocator's other
        // way to fail. The next block is the overflow's.
        put(image.base + CURSOR, 0u32);
        let last = image.units / 4096 - 1;
        let length = |i: usize| if i == last { 65_536 - 16 } else { 65_536 };
        let whole: Vec<usize> = (0..=last).map(|i| image.alloc(length(i))).collect();
        assert!(whole.iter().all(|&b| image.in_heap(b)));
        assert_eq!(image.free_units(), 1);
        assert!(image.in_spare(image.alloc(16), 16), "no run, one unit free");
        assert_eq!(image.free_units(), 1, "and it stays free");
        let end = image.heap() + 2 * MIB - 16;
        image.take_unit(end);
        assert_eq!(image.free_units(), 0);
        let over = image.alloc(4000);
        assert!(image.in_spare(over, 4000));
        // No run long enough, but units free: the same, and none of them taken.
        image.free(whole[5], 160);
        let longer = image.alloc(176);
        assert!(image.in_spare(longer, 176) && longer != over);
        assert_eq!(image.free_units(), 10);
        assert_eq!(image.alloc(160), whole[5], "what fits is still the heap's");
        assert_eq!(image.free_units(), 0);

        // The overflow full as well: memory that is there, and never the heap's bitmap.
        let mut others = Vec::new();
        while SPILLED.load(Ordering::Relaxed) == 0 {
            others.push(image.alloc(32_768));
        }
        let spilled = others.pop().unwrap();
        assert!(image.in_spare(spilled, 65_536), "a whole block's room at the end");
        assert!(others.iter().all(|&b| image.in_spare(b, 32_768) && b + 32_768 <= spilled));
        image.free(spilled, 32_768);
        assert_eq!(image.free_units(), 0, "the title's free is not asked for it");

        // Across frames: a block given back is in use for three flips, then given again.
        let mut back = [[over, 0, 4000, 16], [longer, 0, 176, 16], [whole[0], 0, 65_536, 16]];
        let in_use = |image: &Image| {
            let Room::Here(units) = &*room() else { panic!("no overflow") };
            (units.in_use, image.free_units())
        };
        let before = in_use(&image);
        image.flip(&mut back);
        image.flip(&mut []);
        assert_eq!(in_use(&image), before, "frames in flight may read them");
        image.flip(&mut []);
        assert_eq!(in_use(&image), (before.0 - 250 - 11, 4096));
        assert_eq!(image.alloc(65_536), whole[0]);
        // (The search goes on from the last run given, so the room behind it comes first.)
        let again: Vec<usize> = (0..12).map(|_| image.alloc(4000)).take_while(|&b| b != over).collect();
        assert!(again.len() < 12, "the overflow's room is used again");
        again.iter().chain([&over]).for_each(|&b| image.free(b, 4000));
        others.iter().for_each(|&b| image.free(b, 32_768));
        assert_eq!(in_use(&image).0, 1, "the one unit given first");
        whole.iter().enumerate().for_each(|(i, &b)| image.free(b, length(i)));
        image.free(end, 16);
        assert_eq!(image.free_units(), image.units);

        // Several threads, the heap too small for what they hold: no block of the overflow is
        // another's. (Of the heap's some are, with or without the hooks: the title moves its cursor
        // before it marks a run taken, and in a nearly full heap another thread comes round to the
        // run in between.)
        let gave = GIVEN.load(Ordering::Relaxed);
        std::thread::scope(|s| {
            for thread in 0..8usize {
                let image = &image;
                s.spawn(move || {
                    let mut held = std::collections::VecDeque::new();
                    for i in 0..6000usize {
                        let bytes = sizes(i * 7 + thread) * 4;
                        let block = image.alloc(bytes);
                        assert!(image.in_heap(block) || image.in_spare(block, bytes));
                        let mark = (thread << 32 | i) as u64;
                        // SAFETY: this thread's block.
                        unsafe { std::slice::from_raw_parts_mut(block as *mut u64, bytes / 8) }.fill(mark);
                        held.push_back((block, bytes, mark));
                        if held.len() > 110 {
                            let (block, bytes, mark) = held.pop_front().unwrap();
                            // SAFETY: as above.
                            assert!(image.in_heap(block) || unsafe { std::slice::from_raw_parts(block as *const u64, bytes / 8) }.iter().all(|&w| w == mark));
                            image.free(block, bytes);
                        }
                    }
                    held.iter().for_each(|&(block, bytes, _)| image.free(block, bytes));
                });
            }
        });
        assert!(GIVEN.load(Ordering::Relaxed) > gave, "the overflow was used");
        assert_eq!(in_use(&image), (1, image.units));
    }

    /// What a count costs, over a bitmap of the title's size.
    #[test]
    #[ignore = "a timing"]
    fn the_count_costs() {
        let bitmap = vec![0x5555_5555u32; 18 * MIB / UNIT / 32];
        let start = Instant::now();
        let mut n = 0;
        for _ in 0..1000 {
            // SAFETY: the vector's words.
            n += unsafe { bits_set(std::hint::black_box(bitmap.as_ptr() as usize), bitmap.len()) };
        }
        eprintln!("{:.1} us a count ({n})", start.elapsed().as_secs_f64() * 1e3);
    }
}
