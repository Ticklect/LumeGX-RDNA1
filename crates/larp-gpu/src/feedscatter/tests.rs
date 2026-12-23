use super::{CHUNK, Copy, Plan, plan};

/// What the program writes for `plan`, run on the CPU: each dispatch's
/// runs in turn, byte by byte, from `sources` into `dst`. Checks on the
/// way that the runs of a batch share no byte.
fn emulate(plan: &Plan, sources: &[Vec<u8>], dst: &mut [u8]) {
    let mut written = vec![usize::MAX; dst.len()];
    let mut batch = 0;
    for d in &plan.dispatches {
        if d.barrier {
            batch += 1;
        }
        for r in &plan.table[d.first as usize..(d.first + d.groups) as usize] {
            let (at, from, n) = (r[0] as usize, r[1] as usize, r[2] as usize);
            for k in 0..n {
                assert_ne!(written[at + k], batch, "two runs of one batch share byte {}", at + k);
                written[at + k] = batch;
                dst[at + k] = sources[d.source][from + k];
            }
        }
    }
}

/// The copies one after the other, as the copy queue's runs make them.
fn sequential(copies: &[Copy], sources: &[Vec<u8>], dst: &mut [u8]) {
    for c in copies {
        let (at, from, n) = (c.at as usize, c.offset as usize, c.len as usize);
        dst[at..at + n].copy_from_slice(&sources[c.source][from..from + n]);
    }
}

fn xorshift(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

/// Random sends like the feed's: unaligned destinations, sources on 16
/// bytes in two arenas, runs that touch, overlap later ones or lie inside
/// them, runs of 4 bytes and of more than a chunk, gaps left alone.
pub(super) fn random_send(seed: &mut u64, n: usize, size: u64) -> (Vec<Copy>, Vec<Vec<u8>>) {
    let sources: Vec<Vec<u8>> = (0..2).map(|_| (0..(1 << 16)).map(|_| xorshift(seed) as u8).collect()).collect();
    let mut cursor = [0u64; 2];
    let mut copies: Vec<Copy> = Vec::new();
    for _ in 0..n {
        let source = (xorshift(seed) % 2) as usize;
        let len = match xorshift(seed) % 8 {
            0 => 4,
            1 => 1 + xorshift(seed) % 3,
            2 => CHUNK + xorshift(seed) % 3000,
            _ => 1 + xorshift(seed) % 200,
        };
        let at = match (xorshift(seed) % 5, copies.last()) {
            // Touching the previous one.
            (0, Some(p)) => p.at + p.len,
            // Over part of the previous one (a later announcement).
            (1, Some(p)) => p.at + p.len / 2,
            _ => xorshift(seed) % (size - len),
        }
        .min(size - len);
        let offset = if cursor[source] + len > (1 << 16) { 0 } else { cursor[source] };
        cursor[source] = (offset + len).next_multiple_of(16);
        copies.push(Copy { source, offset, at, len });
    }
    (copies, sources)
}

#[test]
fn the_plan_writes_what_the_copies_write_in_order_and_leaves_the_gaps() {
    let mut seed = 0x5DEE_CE66_D1CE_4E5Bu64;
    for round in 0..200 {
        let size = 1 << 16;
        let (copies, sources) = random_send(&mut seed, 1 + round * 3, size);
        let start: Vec<u8> = (0..size).map(|_| xorshift(&mut seed) as u8).collect();
        let (mut want, mut got) = (start.clone(), start.clone());
        sequential(&copies, &sources, &mut want);
        let plan = plan(&copies).expect("offsets fit");
        emulate(&plan, &sources, &mut got);
        assert_eq!(want, got, "round {round}");
        for r in &plan.table {
            assert!(r[2] as u64 <= CHUNK + 4 && r[2] > 0);
        }
        // A piece cut from a run ends on four bytes (no dword shared by two).
        for w in plan.table.windows(2) {
            if w[0][0] + w[0][2] == w[1][0] && w[0][1] + w[0][2] == w[1][1] {
                assert_eq!((w[1][0]) % 4, 0);
            }
        }
    }
}

#[test]
fn runs_that_continue_one_another_are_one_and_long_ones_are_cut_on_four_bytes() {
    let c = |at, offset, len| Copy { source: 0, offset, at, len };
    let p = plan(&[c(10, 0, 6), c(16, 6, 10), c(26, 16, 2)]).unwrap();
    assert_eq!(p.table, vec![[10, 0, 18, 0]]);
    assert_eq!(p.dispatches.len(), 1);
    assert!(!p.dispatches[0].barrier);
    let p = plan(&[c(3, 0, 3000)]).unwrap();
    assert_eq!(p.table, vec![[3, 0, 1021, 0], [1024, 1021, 1024, 0], [2048, 2045, 955, 0]]);
    assert_eq!(p.bytes, 3000);
}

#[test]
fn an_overlap_waits_behind_a_barrier_and_a_covered_copy_is_left_out() {
    let c = |at, offset, len| Copy { source: 0, offset, at, len };
    // The second writes over part of the first: a batch of its own.
    let p = plan(&[c(0, 0, 8), c(4, 16, 8)]).unwrap();
    assert_eq!(p.batches, 2);
    assert_eq!(p.dispatches.iter().filter(|d| d.barrier).count(), 1);
    // The first is all under the second: left out.
    let p = plan(&[c(4, 0, 4), c(0, 16, 16)]).unwrap();
    assert_eq!(p.table, vec![[0, 16, 16, 0]]);
    // Two sources in one batch: a dispatch each, no barrier between.
    let p = plan(&[Copy { source: 1, offset: 0, at: 0, len: 4 }, Copy { source: 0, offset: 0, at: 8, len: 4 }]).unwrap();
    assert_eq!(p.dispatches.len(), 2);
    assert!(p.dispatches.iter().all(|d| !d.barrier));
}

#[test]
fn nothing_or_too_far_is_no_pass() {
    assert_eq!(plan(&[]).unwrap(), Plan::default());
    assert_eq!(plan(&[Copy { source: 0, offset: 0, at: 5, len: 0 }]).unwrap().dispatches.len(), 0);
    assert!(plan(&[Copy { source: 0, offset: 0, at: u64::from(u32::MAX) - 2, len: 8 }]).is_none());
}

/// On the card: a few hundred runs scattered into a buffer whose bytes the
/// card wrote before give the bytes the same copies give by
/// `CopyBufferRegion` (and the CPU's model), gaps kept.
#[test]
#[ignore = "requires D3D12, no title"]
fn the_scatter_on_the_card_gives_the_copies_bytes() {
    use crate::hostmem::Pool;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    let host = crate::host::host().expect("D3D12");
    let size: u64 = 1 << 16;
    let mut seed = 0xA076_1D64_78BD_642Fu64;
    let (copies, sources) = random_send(&mut seed, 600, size);
    let start: Vec<u8> = (0..size).map(|_| xorshift(&mut seed) as u8).collect();
    let mut want = start.clone();
    sequential(&copies, &sources, &mut want);
    // SAFETY: mapped upload buffers written before any list reads them;
    // every list is executed and waited for before its buffers are read or
    // dropped.
    unsafe {
        let upload = |bytes: &[u8]| -> ID3D12Resource {
            let (buffer, data) = host.upload_buffer(Pool::Bind, bytes.len() as u64).unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            buffer
        };
        let srcs: Vec<ID3D12Resource> = sources.iter().map(|s| upload(s)).collect();
        let first = upload(&start);
        let by_copies = host.uav_buffer(Pool::Bind, size).unwrap();
        let by_scatter = host.uav_buffer(Pool::Bind, size).unwrap();
        let run = |record: &dyn Fn(&windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList)| {
            let list = host.new_list().unwrap();
            record(list.list());
            list.close();
            host.execute(&[&list]);
            list.release();
        };
        // The bytes "the card wrote before".
        run(&|l| {
            l.CopyBufferRegion(&by_copies, 0, &first, 0, size);
            l.CopyBufferRegion(&by_scatter, 0, &first, 0, size);
        });
        // The copies, a list for each of the copy queue's runs.
        let refs: Vec<(usize, u64, u64)> = copies.iter().map(|c| (0usize, c.at, c.len)).collect();
        let (batches, _) = crate::host::plan_copy_runs(refs.len(), false, |i| refs[i]);
        for batch in &batches {
            run(&|l| {
                for &i in batch {
                    let c = copies[i];
                    l.CopyBufferRegion(&by_copies, c.at, &srcs[c.source], c.offset, c.len);
                }
            });
        }
        let plan = plan(&copies).unwrap();
        assert!(plan.batches > 1 && plan.table.len() > 300, "{} batches, {} runs", plan.batches, plan.table.len());
        let source_refs: Vec<&ID3D12Resource> = srcs.iter().collect();
        let scatter = super::prepared(crate::host::started() + 1, &by_scatter, &source_refs, plan)
            .expect("the scatter's pipeline or table memory could not be had");
        // As the sends ahead record it (`crate::aheadlist`): into a list
        // that is lost, and from what was kept into another.
        let lost = host.new_list().unwrap();
        let ahead = crate::aheadlist::AheadList::new(lost.list().clone());
        ahead.scatter(scatter);
        lost.close();
        run(&|l| ahead.again(l));
        let read = |buffer: &ID3D12Resource| -> Vec<u8> {
            let back = host.read_back_buffer(Pool::Bind, size).unwrap();
            run(&|l| l.CopyBufferRegion(&back, 0, buffer, 0, size));
            let mut ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size as usize).to_vec();
            back.Unmap(0, None);
            bytes
        };
        let (a, b) = (read(&by_copies), read(&by_scatter));
        assert_eq!(a, want, "CopyBufferRegion against the CPU's model");
        let differ = a.iter().zip(&b).filter(|(x, y)| x != y).count();
        assert_eq!(differ, 0, "scatter against CopyBufferRegion: {differ} bytes differ");
    }
}
