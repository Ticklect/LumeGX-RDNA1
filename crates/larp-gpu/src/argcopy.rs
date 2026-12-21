//! Copies of what a title list command's arguments point to, so the command can be recorded
//! after the caller may let go of that memory: a block each ([`Block`]), or the pages of a
//! written-down list (`crate::argpages`).

/// Memory a command's argument points to, with the alignment of any of them.
pub(crate) type Block = Box<[u128]>;

/// Where the copies of what a command's arguments point to go: a block each ([`Block`]), or the
/// pages of a written-down list (`crate::argpages`).
pub(crate) trait Keep {
    /// A copy of `bytes` bytes at `from`, 16-byte aligned, that lives as long as the keeper:
    /// its address.
    ///
    /// # Safety
    /// `from` is readable for `bytes` bytes.
    unsafe fn keep(&mut self, from: *const u8, bytes: usize) -> u64;
}

impl Keep for Vec<Block> {
    unsafe fn keep(&mut self, from: *const u8, bytes: usize) -> u64 {
        let mut block = vec![0u128; bytes.div_ceil(16)].into_boxed_slice();
        // SAFETY: the caller's.
        unsafe { std::ptr::copy_nonoverlapping(from, block.as_mut_ptr().cast::<u8>(), bytes) };
        let at = block.as_ptr() as u64;
        self.push(block);
        at
    }
}

impl Keep for crate::argpages::Pages {
    unsafe fn keep(&mut self, from: *const u8, bytes: usize) -> u64 {
        // SAFETY: the caller's.
        unsafe { self.copy(from, bytes) }
    }
}

/// Copies `bytes` bytes at `at` and puts the copy's address into `at`.
pub(crate) fn own(at: &mut u64, bytes: usize, blocks: &mut impl Keep) {
    if *at == 0 || bytes == 0 {
        return;
    }
    // SAFETY: the title passes that many bytes to the method.
    *at = unsafe { blocks.keep(*at as *const u8, bytes) };
}

/// Copies what the arguments of the method at `slot` (of the newer table) point to.
pub(crate) fn own_all(slot: usize, a: &mut [u64; 7]) -> Vec<Block> {
    let mut b = Vec::new();
    own_into(slot, a, &mut b);
    b
}

/// [`own_all`], into `b`.
pub(crate) fn own_into(slot: usize, a: &mut [u64; 7], b: &mut impl Keep) {
    let n = |v: u64| v as u32 as usize;
    match slot {
        // Texture copies: two locations and a box.
        16 | 85 => {
            own(&mut a[0], 48, b);
            own(&mut a[4], 48, b);
            own(&mut a[5], 24, b);
        }
        // Viewports, scissors, the blend factor.
        21 => {
            let c = n(a[0]);
            own(&mut a[1], c * 24, b);
        }
        22 => {
            let c = n(a[0]);
            own(&mut a[1], c * 16, b);
        }
        23 => own(&mut a[0], 16, b),
        // Barriers, descriptor heaps.
        26 => {
            let c = n(a[0]);
            own(&mut a[1], c * 32, b);
        }
        32 => {
            let c = n(a[0]);
            own(&mut a[1], c * 8, b);
        }
        // Root constants.
        39 | 40 => {
            let c = n(a[1]);
            own(&mut a[2], c * 4, b);
        }
        // Index and vertex buffers.
        47 => own(&mut a[0], 16, b),
        48 => {
            let c = n(a[1]);
            own(&mut a[2], c * 16, b);
        }
        // Targets.
        50 => {
            let c = if n(a[2]) != 0 { 1 } else { n(a[0]) };
            own(&mut a[1], c * 8, b);
            own(&mut a[3], 8, b);
        }
        // A target's clear.
        52 => {
            own(&mut a[1], 16, b);
            let c = n(a[2]);
            own(&mut a[3], c * 16, b);
        }
        // Barrier groups: kind, count, pointer.
        146 => {
            let c = n(a[0]);
            own(&mut a[1], c * 16, b);
            for g in 0..if a[1] == 0 { 0 } else { c } {
                let at = (a[1] + g as u64 * 16) as *mut u32;
                // SAFETY: a group in the copy just made.
                let (kind, count, mut records) = unsafe { (*at, *at.add(1), *at.add(2).cast::<u64>()) };
                own(&mut records, count as usize * [16, 64, 40][kind.min(2) as usize], b);
                // SAFETY: as above.
                unsafe { *at.add(2).cast::<u64>() = records };
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commands_memory_is_copied_with_what_it_names() {
        let barriers = [7u64; 10];
        let groups = [2u64 | 2 << 32, barriers.as_ptr() as u64];
        let mut args = [1, groups.as_ptr() as u64, 0, 0, 0, 0, 0];
        let blocks = own_all(146, &mut args);
        assert_eq!(blocks.len(), 2);
        assert_ne!(args[1], groups.as_ptr() as u64);
        // SAFETY: the copies, alive in `blocks`.
        unsafe {
            let group = args[1] as *const u64;
            assert_eq!(*group, groups[0]);
            assert_ne!(*group.add(1), groups[1]);
            assert_eq!(std::slice::from_raw_parts(*group.add(1) as *const u64, 10), &barriers);
        }
        // No pointer, no copy.
        assert!(own_all(50, &mut [0; 7]).is_empty());
    }

    #[test]
    fn a_commands_memory_is_copied_into_a_lists_pages_alike() {
        let barriers = [7u64; 10];
        let groups = [2u64 | 2 << 32, barriers.as_ptr() as u64];
        let constants = [1u32, 2, 3, 4, 5];
        let mut pages = crate::argpages::Pages::default();
        let mut args = [1, groups.as_ptr() as u64, 0, 0, 0, 0, 0];
        own_into(146, &mut args, &mut pages);
        let mut roots = [0, 5, constants.as_ptr() as u64, 0, 0, 0, 0];
        own_into(39, &mut roots, &mut pages);
        assert_eq!(pages.held(), (1, 0));
        // SAFETY: the copies, alive in `pages`.
        unsafe {
            let group = args[1] as *const u64;
            assert_eq!(*group, groups[0]);
            assert_ne!(*group.add(1), groups[1]);
            assert_eq!(std::slice::from_raw_parts(*group.add(1) as *const u64, 10), &barriers);
            assert_ne!(roots[2], constants.as_ptr() as u64);
            assert_eq!(std::slice::from_raw_parts(roots[2] as *const u32, 5), &constants);
        }
    }
}
