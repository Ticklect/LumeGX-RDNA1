//! First-fit alias placement. The caller fixes member order, alignment,
//! heap tier and which member pairs may overlap. This changes only how
//! the first legal offset is found; no ranges are shrunk or reused early.

/// Insert into the spans sorted by start. For a conflicting span [from,to),
/// any later aligned start below `to` still collides, so jump to the first
/// aligned start at or after `to`. Once the next span starts beyond our end,
/// none of the remaining spans can conflict. This visits each prior span
/// at most once, rather than rescanning the spans for every candidate end.
pub(super) fn place(
    spans: &mut Vec<(u64, u64, usize)>,
    shares: &[bool],
    member: usize,
    size: u64,
    alignment: u64,
) -> Option<u64> {
    if alignment == 0 || size == 0 {
        return None;
    }
    let mut at = 0;
    let mut end = size;
    for &(from, to, other) in spans.iter() {
        if from >= end {
            break;
        }
        if to > at && !shares[other] {
            at = to.checked_next_multiple_of(alignment)?;
            end = at.checked_add(size)?;
        }
    }
    let idx = spans.partition_point(|span| span.0 <= at);
    spans.insert(idx, (at, end, member));
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent reference: original policy tries 0 and the sorted ends
    // of *all* placed members, aligning each candidate and checking all
    // incompatible overlaps. Offsets must match, not just total bytes.
    fn reference(spans: &[(u64, u64, usize)], shares: &[bool], size: u64, alignment: u64) -> u64 {
        let mut ends = vec![0];
        ends.extend(spans.iter().map(|s| s.1));
        ends.sort_unstable();
        ends.dedup();
        ends.into_iter()
            .map(|e| e.next_multiple_of(alignment))
            .find(|&at| spans.iter().all(|&(a, b, j)| b <= at || a >= at + size || shares[j]))
            .unwrap()
    }

    #[test]
    fn offsets_match_even_with_holes_aliases_ties_and_different_alignments() {
        let mut rng = 0x11c0ffeeu32;
        let mut next = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            rng
        };
        for share_pc in [0, 10, 50, 90, 100] {
            for tiers in [1, 3] {
                for _ in 0..20 {
                    let mut heaps = vec![Vec::new(); tiers];
                    let mut reference_heaps = heaps.clone();
                    for i in 0..64 {
                        let heap = next() as usize % tiers;
                        let alignment = 1 << ((next() >> 24) % 6);
                        let size = u64::from(1 + ((next() >> 8) % 200));
                        let shares: Vec<_> = (0..i).map(|_| (next() >> 8) % 100 < share_pc).collect();
                        let expected = reference(&reference_heaps[heap], &shares, size, alignment);
                        let actual = place(&mut heaps[heap], &shares, i, size, alignment);
                        assert_eq!(actual, Some(expected));
                        reference_heaps[heap].push((expected, expected + size, i));
                    }
                }
            }
        }
    }

    #[test]
    fn unrepresentable_offsets_fail_without_reserving_a_range() {
        let mut spans = vec![(0, u64::MAX - 1, 0)];
        let initial = spans.clone();
        assert_eq!(place(&mut spans, &[false], 1, 1, 64), None); // align overflows
        assert_eq!(place(&mut spans, &[false], 1, 4, 1), None); // end overflows
        assert_eq!(place(&mut spans, &[true], 1, 1, 0), None);
        assert_eq!(place(&mut spans, &[true], 1, 0, 1), None);
        assert_eq!(spans, initial);
        assert_eq!(place(&mut spans, &[true], 1, 4, 64), Some(0)); // alias fits
    }
}
