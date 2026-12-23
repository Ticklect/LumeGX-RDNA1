//! How much of what closes send did not change since the close before
//! (`LARP_OBJECT_UNCHANGED_COUNT=1`, off unless set): a count, nothing is left out for it.
//! Leaving the unchanged parts out was measured offline and costs more than it saves: to read a
//! part and take its hash takes longer than to copy it to upload memory
//! (`closes::benchmark_unchanged_parts`), whatever does not change.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Bytes looked at as one.
pub(super) const PART: usize = 16 << 10;

/// Whether closes are counted.
pub(super) fn counting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_OBJECT_UNCHANGED_COUNT").is_ok_and(|v| v.trim() == "1"))
}

/// Closes looked at, their bytes, those with a close before to hold them against, of them those
/// in parts as they were at it; closes with every part as it was.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The parts of `now` and those of the close `before` of the same bytes (`len`): how many bytes
/// are in parts that did not change.
fn same_bytes(before: &[u64], now: &[u64], len: usize) -> usize {
    let same = before.iter().zip(now).enumerate().filter(|(_, (b, n))| b == n);
    same.map(|(i, _)| PART.min(len - i * PART)).sum()
}

/// A close of `shadow` just sent its bytes: they are read once more and held against `last`, the
/// close's before (none yet: empty). Said every ten seconds, since the start.
pub(super) fn count(shadow: &super::Shadow, last: &mut Vec<u64>) {
    let len = shadow.len as usize;
    let mut part = [0u8; PART];
    let mut now = Vec::with_capacity(len.div_ceil(PART));
    for at in (0..len).step_by(PART) {
        let part = &mut part[..PART.min(len - at)];
        if !crate::host::read_title((shadow.start as usize + at) as *const u8, part) {
            last.clear();
            return;
        }
        now.push(hash(part));
    }
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(len as u64, Relaxed);
    if !last.is_empty() {
        let same = same_bytes(last, &now, len);
        COUNTS[2].fetch_add(len as u64, Relaxed);
        COUNTS[3].fetch_add(same as u64, Relaxed);
        COUNTS[4].fetch_add(u64::from(same == len), Relaxed);
    }
    *last = now;
    static SAID: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let tens = START.get_or_init(std::time::Instant::now).elapsed().as_secs() / 10;
    if SAID.fetch_max(tens, Relaxed) < tens {
        let [closes, bytes, held, same, whole] = [0, 1, 2, 3, 4].map(|i| COUNTS[i].load(Relaxed));
        tracing::info!(
            "buffer objects: {closes} closes sent {} MB; of {} MB with a close before them {} MB did not change, {whole} \
             closes changed nothing (since the start, LARP_OBJECT_UNCHANGED_COUNT=1)",
            bytes >> 20,
            held >> 20,
            same >> 20,
        );
    }
}

/// The high and the low half of a product, folded.
#[inline(always)]
fn fold(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    p as u64 ^ (p >> 64) as u64
}

/// 64 bits of `bytes` and their length.
#[inline]
pub(super) fn hash(bytes: &[u8]) -> u64 {
    const K: [u64; 5] =
        [0x9e37_79b9_7f4a_7c15, 0xc2b2_ae3d_27d4_eb4f, 0x1656_67b1_9e37_79f9, 0xd6e8_feb8_6659_fd93, 0xa076_1d64_78bd_642f];
    let word = |b: &[u8]| u64::from_le_bytes(b.try_into().expect("eight bytes"));
    let mut lanes = [K[1], K[2], K[3], K[4]];
    let mut blocks = bytes.chunks_exact(64);
    for block in &mut blocks {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let (a, b) = (word(&block[i * 16..i * 16 + 8]), word(&block[i * 16 + 8..i * 16 + 16]));
            // (`b` once more outside the product: a factor of 0 loses neither word.)
            *lane = fold(*lane ^ a, b ^ K[i]).wrapping_add(b.rotate_left(23)) ^ *lane >> 7;
        }
    }
    let mut end = [0u8; 64];
    let rest = blocks.remainder();
    end[..rest.len()].copy_from_slice(rest);
    let mut all = bytes.len() as u64 ^ K[0];
    for (i, pair) in end.chunks_exact(16).enumerate() {
        all = fold(all ^ word(&pair[..8]), word(&pair[8..]) ^ K[i]).wrapping_add(word(&pair[8..]));
    }
    for (lane, k) in lanes.into_iter().zip(K) {
        all = fold(all ^ lane, k).wrapping_add(lane.rotate_left(17));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_and_the_length_change_the_hash() {
        for len in [0usize, 1, 15, 16, 63, 64, 65, 1000, PART] {
            let mut bytes: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
            let was = hash(&bytes);
            for at in (0..len).step_by(if len > 1000 { 61 } else { 1 }) {
                bytes[at] ^= 1;
                assert_ne!(hash(&bytes), was, "byte {at} of {len}");
                bytes[at] ^= 1;
            }
            assert_eq!(hash(&bytes), was);
            bytes.push(0);
            assert_ne!(hash(&bytes), was);
        }
    }

    #[test]
    fn the_last_part_counts_its_own_bytes() {
        let len = 2 * PART + 100;
        assert_eq!(same_bytes(&[1, 2, 3], &[1, 2, 3], len), len);
        assert_eq!(same_bytes(&[1, 2, 3], &[1, 9, 3], len), PART + 100);
        assert_eq!(same_bytes(&[1, 2, 3], &[0, 0, 0], len), 0);
    }
}
