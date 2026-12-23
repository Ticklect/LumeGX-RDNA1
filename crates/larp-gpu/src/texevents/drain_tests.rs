use super::*;

#[test]
fn empty_and_mirror_only_queue_keep_event_order() {
    let mut q = Queue::default();
    assert!(q.unread().is_empty() && q.drain_events().is_none());
    q.mirrors = vec![5, 4, 5, 8];
    assert!(q.unread().is_empty());
    let (_, mirrors, _) = q.drain_events().unwrap();
    assert_eq!(mirrors, [5, 4, 5, 8]);
    assert!(q.unread().is_empty() && q.drain_events().is_none());
}

#[test]
#[ignore = "requires D3D12, no title"]
fn reading_upload_delays_the_whole_batch_until_ready_or_dropped() {
    let key = [3, 0, 0, 0, 64, 0, 64, (1 << 16) | 1, 28, 1, 0, 0, 0, 0];
    let shape = handle_shape(&key, 0).unwrap();
    let hosted = Hosted::for_handle(&shape).unwrap();
    let late = Late::new(hosted.clone(), shape, 0);
    let mut q = Queue::default();
    q.uploads.push(Pending {
        late: late.clone(),
        frame: 4,
    });
    q.unbind.push((17, hosted));
    q.bytes = 128;
    for state in [Bytes::Waiting, Bytes::Reading] {
        *late.state() = state;
        let work = q.unread();
        assert_eq!(work.len(), 1);
        assert!(Arc::ptr_eq(&work[0], &late));
        assert_eq!(q.bytes, 128);
        assert_eq!(q.unbind.len(), 1);
    }
    q.mirrors.push(19);
    *late.state() = Bytes::Dropped;
    assert!(q.unread().is_empty());
    let (uploads, mirrors, unbind) = q.drain_events().expect("drained");
    assert_eq!(q.bytes, 0);
    assert_eq!(unbind[0].0, 17);
    assert_eq!(mirrors, [19]);
    assert!(Arc::ptr_eq(&uploads[0].late, &late));
    assert!(q.unread().is_empty() && q.drain_events().is_none());
}

#[test]
fn budgeted_drain_defers_refills_but_never_first_fills() {
    let item = |urgent, bytes, hosted| DrainItem {
        urgent,
        bytes,
        charge: bytes,
        hosted,
    };
    // Budget 10: a refill of 6 goes, the next refill of 6 does not fit
    // and waits with the later upload of its texture, a smaller refill
    // of another texture still fits, and the urgent first fill goes
    // however large.
    let items = [
        item(false, 6, 1),
        item(false, 6, 2),
        item(false, 1, 2),
        item(false, 4, 3),
        item(true, 100, 4),
    ];
    assert_eq!(select_drain(&items, 10, 0), [true, false, false, true, true]);
    // Progress: a refill larger than the whole budget drains alone
    // rather than wait forever, and the next refill waits.
    let items = [item(false, 100, 1), item(false, 1, 2)];
    assert_eq!(select_drain(&items, 10, 0), [true, false]);
    // An earlier refill of a texture whose first fill is in the same
    // snapshot is urgent with it: it is not left behind to overwrite
    // the fill at a later drain.
    let items = [item(false, 100, 1), item(false, 100, 2), item(true, 100, 2)];
    assert_eq!(select_drain(&items, 10, 0), [true, true, true]);
    // No budget takes everything, in order.
    assert_eq!(select_drain(&items, 0, 0), [true, true, true]);
    assert!(select_drain(&[], 10, 0).is_empty());
    // The count budget bounds many tiny refills however small, and an
    // already-read refill charges only its copy recording.
    let items = [item(false, 1, 1), item(false, 1, 2), item(false, 1, 3)];
    assert_eq!(select_drain(&items, 10, 2), [true, true, false]);
    let mut read = item(false, 100, 2);
    read.charge = 4;
    let items = [item(false, 6, 1), read];
    assert_eq!(select_drain(&items, 10, 0), [true, true]);
    // A retry already detiled with A must not overwrite a later write B.
    // Queue order is the copy order inside a drain; use distinct bytes to
    // detect regressions even if the same number of uploads is selected.
    let items = [item(false, 6, 1), item(false, 6, 2), item(true, 100, 2)];
    let payload = [0, 0x14, 0xa9];
    let take = select_drain(&items, 10, 0);
    let mut pixel = 0;
    for this_drain in [true, false] {
        for i in 0..items.len() {
            if items[i].hosted == 2 && take[i] == this_drain {
                pixel = payload[i];
            }
        }
    }
    assert_eq!(pixel, 0xa9);
    // An unrelated retry remains budgeted.
    assert_eq!(select_drain(&[item(false, 6, 1), item(false, 6, 2), item(true, 100, 3)], 10, 0),
               [true, false, true]);
}

#[test]
fn a_failed_whole_read_cannot_be_proven_complete_by_a_64k_sample() {
    assert_eq!(failed_read_estimate(0, 0), 0);
    assert_eq!(failed_read_estimate(65_536, 0), 65_536);
    // First page resident, an interior page absent: the sample says all mapped
    // but the full copy failed. Keep a retry until the complete read succeeds.
    assert_eq!(failed_read_estimate(65_536, 65_536), 1);
    assert_eq!(failed_read_estimate(131_072, 65_536), 65_536);
}
