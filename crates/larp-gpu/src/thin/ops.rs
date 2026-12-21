//! The calls of a list written down (`crate::thin`), in a compact form: one 24-byte [`Op`] a
//! call, with its fields as the method takes them, and side vectors for what does not fit.
//!
//! The frequent calls are typed by the shape of their arguments: a table or a root view (a
//! 32-bit root index and a 64-bit value), up to five 32-bit words (a constant, a draw, an indexed
//! draw, a dispatch, a mesh dispatch), root constants (index, count, values, offset) and calls of
//! one word (a pipeline, a quad mask, an index buffer view, a blend factor, a topology, a stencil
//! reference). Any other method keeps its seven argument words in [`Ops::words`]. Every form is
//! recorded by the same method of the same slot with the same arguments: the 32-bit ones are kept
//! as the 32 bits the method reads, the rest of a register as it was is never read. Target and
//! depth view slots taken with a call ([`Op::Views`]) and the blocks of copied arguments when the
//! list has no pages go to their own vectors, so the operations stay one size.

use crate::descriptor::RtvRecord;
use crate::argcopy::Block;

/// A call written down; see the module.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Op {
    /// A method by its slot: its seven argument words at `at` in [`Ops::words`].
    Call {
        slot: u8,
        at: u32,
    },
    /// `(u32, u64)`: a descriptor table, a root view.
    Bind {
        slot: u8,
        root: u32,
        value: u64,
    },
    /// Up to five 32-bit words: a constant, a draw, an indexed draw, a dispatch, a mesh dispatch.
    Small {
        slot: u8,
        a: [u32; 5],
    },
    /// Root constants: `(root, count, values, offset)`.
    Constants {
        slot: u8,
        root: u32,
        count: u32,
        offset: u32,
        values: u64,
    },
    /// One word: a pipeline, a quad mask, a pointer to an index buffer view or a blend factor, a
    /// topology, a stencil reference; the close.
    One {
        slot: u8,
        a: u64,
    },
    /// The depth clear's six arguments at `at` in [`Ops::words`].
    ClearDepth {
        at: u32,
    },
    DepthBounds(f32, f32),
    Reset {
        allocator: u64,
        pipeline: u64,
    },
    /// Memory the list handed the title at the call: its address and size.
    Upload {
        at: u64,
        size: u64,
    },
    /// The target and depth view slots the next call names, as they were at the call
    /// ([`Ops::views`]).
    Views {
        start: u32,
        len: u32,
    },
    /// The calling thread's last fill and root view size (`crate::thin::filled`, `sized`).
    Fill {
        table: u64,
        layout: u64,
    },
    Sized {
        compute: bool,
        address: u64,
        size: u64,
    },
}

const _: () = assert!(size_of::<Op>() <= 24);

/// The shape of a slot's arguments ([`Op`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Shape {
    Generic,
    Bind,
    Small(usize),
    Constants,
    One,
}

/// The shape of the newer table's method at `slot`, by its signature (`crate::list`'s tables).
pub(super) const fn shape(slot: usize) -> Shape {
    match slot {
        // Tables (compute, graphics); root views: constant buffer, shader resource, unordered
        // access, compute and graphics.
        35 | 36 | 41..=46 => Shape::Bind,
        // A constant `(root, value, offset)`; a dispatch and a mesh dispatch `(x, y, z)`.
        37 | 38 | 14 | 129 => Shape::Small(3),
        // A draw `(vertices, instances, first, first instance)`.
        12 => Shape::Small(4),
        // An indexed draw `(indices, instances, first, base, first instance)`.
        13 => Shape::Small(5),
        39 | 40 => Shape::Constants,
        // Topology, blend factor, stencil reference, pipeline, index buffer, quad mask.
        20 | 23 | 24 | 25 | 47 | 142 => Shape::One,
        _ => Shape::Generic,
    }
}

/// One recording's calls, or a sealed part of them (a chunk).
#[derive(Default)]
pub(super) struct Ops {
    pub(super) ops: Vec<Op>,
    words: Vec<u64>,
    views: Vec<(u64, RtvRecord)>,
    /// Copies of what calls point to, when the list has no pages.
    blocks: Vec<Block>,
}

impl Ops {
    pub(super) fn push(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// The call of `slot` with `a`, in the form of its shape.
    pub(super) fn push_call(&mut self, slot: usize, a: &[u64; 7]) {
        let s = slot as u8;
        let op = match shape(slot) {
            Shape::Bind => Op::Bind {
                slot: s,
                root: a[0] as u32,
                value: a[1],
            },
            Shape::Small(n) => {
                let mut w = [0u32; 5];
                for (k, w) in w.iter_mut().enumerate().take(n) {
                    *w = a[k] as u32;
                }
                Op::Small { slot: s, a: w }
            }
            Shape::Constants => Op::Constants {
                slot: s,
                root: a[0] as u32,
                count: a[1] as u32,
                values: a[2],
                offset: a[3] as u32,
            },
            Shape::One => Op::One { slot: s, a: a[0] },
            Shape::Generic => {
                let at = self.words.len() as u32;
                self.words.extend_from_slice(a);
                Op::Call { slot: s, at }
            }
        };
        self.ops.push(op);
    }

    pub(super) fn push_clear_depth(&mut self, words: [u64; 6]) {
        let at = self.words.len() as u32;
        self.words.extend_from_slice(&words);
        self.ops.push(Op::ClearDepth { at });
    }

    pub(super) fn push_views(&mut self, views: impl Iterator<Item = (u64, RtvRecord)>) {
        let start = self.views.len() as u32;
        self.views.extend(views);
        self.ops.push(Op::Views {
            start,
            len: self.views.len() as u32 - start,
        });
    }

    /// Blocks the calls point into, kept as long as these operations.
    pub(super) fn keep(&mut self, blocks: Vec<Block>) {
        if !blocks.is_empty() {
            self.blocks.extend(blocks);
        }
    }

    /// The slot and argument words of a call of a method (any form but the layer's own), as
    /// they are passed to it: words a method does not read are 0.
    pub(super) fn call_of(&self, op: &Op) -> Option<(usize, [u64; 7])> {
        let mut a = [0u64; 7];
        let slot = match *op {
            Op::Call { slot, at } => {
                let at = at as usize;
                a.copy_from_slice(&self.words[at..at + 7]);
                slot
            }
            Op::Bind { slot, root, value } => {
                (a[0], a[1]) = (u64::from(root), value);
                slot
            }
            Op::Small { slot, a: w } => {
                for (a, w) in a.iter_mut().zip(w) {
                    *a = u64::from(w);
                }
                slot
            }
            Op::Constants {
                slot,
                root,
                count,
                offset,
                values,
            } => {
                (a[0], a[1], a[2], a[3]) =
                    (u64::from(root), u64::from(count), values, u64::from(offset));
                slot
            }
            Op::One { slot, a: w } => {
                a[0] = w;
                slot
            }
            _ => return None,
        };
        Some((usize::from(slot), a))
    }

    /// The depth clear's words at `at`.
    pub(super) fn clear_depth(&self, at: u32) -> [u64; 6] {
        let at = at as usize;
        let mut w = [0; 6];
        w.copy_from_slice(&self.words[at..at + 6]);
        w
    }

    pub(super) fn views(&self, start: u32, len: u32) -> &[(u64, RtvRecord)] {
        &self.views[start as usize..(start + len) as usize]
    }

    pub(super) fn len(&self) -> usize {
        self.ops.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// The bytes these operations take in their vectors.
    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.ops.len() * size_of::<Op>()
            + self.words.len() * 8
            + self.views.len() * size_of::<(u64, RtvRecord)>()
    }

    /// The bytes the vectors hold room for.
    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.ops.capacity() * size_of::<Op>()
            + self.words.capacity() * 8
            + self.views.capacity() * size_of::<(u64, RtvRecord)>()
    }

    /// Emptied for reuse: the vectors keep their room, the blocks go.
    pub(super) fn clear(&mut self) {
        self.ops.clear();
        self.words.clear();
        self.views.clear();
        self.blocks.clear();
    }

    /// Emptied, and room past `bytes` given back.
    #[cfg(test)]
    pub(super) fn clear_within(&mut self, bytes: usize) {
        self.clear();
        if self.capacity_bytes() > bytes {
            self.ops.shrink_to(bytes / size_of::<Op>());
            self.words.shrink_to(bytes / 64);
            self.views.shrink_to(bytes / 256);
        }
    }

    pub(super) fn has_room(&self) -> bool {
        self.ops.capacity() > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 32-bit words of a method's arguments, by its signature in `crate::list`: the bits a
    /// method reads of each argument (`u32`: low half).
    fn read_mask(slot: usize) -> [u64; 7] {
        const W: u64 = u64::MAX;
        const H: u64 = u32::MAX as u64;
        match slot {
            35 | 36 | 41..=46 => [H, W, 0, 0, 0, 0, 0],
            37 | 38 | 14 | 129 => [H, H, H, 0, 0, 0, 0],
            12 => [H, H, H, H, 0, 0, 0],
            13 => [H, H, H, H, H, 0, 0],
            39 | 40 => [H, H, W, H, 0, 0, 0],
            // (A topology and a stencil reference are 32 bits, kept as the whole word: the
            // upper half is passed as the title left it, unread.)
            20 | 23 | 24 | 25 | 47 | 142 => [W, 0, 0, 0, 0, 0, 0],
            _ => [W; 7],
        }
    }

    #[test]
    fn every_form_gives_back_the_bits_its_method_reads() {
        let mut ops = Ops::default();
        let mut made = Vec::new();
        for slot in 0..160usize {
            let a: [u64; 7] = std::array::from_fn(|k| {
                0x9E37_79B9_7F4A_7C15u64.wrapping_mul((slot * 7 + k + 1) as u64)
            });
            ops.push_call(slot, &a);
            made.push((slot, a));
        }
        for (op, (slot, a)) in ops.ops.iter().zip(&made) {
            let (s, got) = ops.call_of(op).unwrap();
            assert_eq!(s, *slot);
            let mask = read_mask(*slot);
            for k in 0..7 {
                assert_eq!(got[k] & mask[k], a[k] & mask[k], "slot {slot} word {k}");
                assert_eq!(
                    got[k] & !mask[k],
                    0,
                    "slot {slot} word {k}: nothing past what is read"
                );
            }
        }
    }

    #[test]
    fn the_hot_forms_take_no_side_words() {
        let mut ops = Ops::default();
        for slot in [
            12, 13, 14, 20, 23, 24, 25, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 129,
            142,
        ] {
            ops.push_call(slot, &[1; 7]);
        }
        assert!(ops.words.is_empty());
        assert_eq!(ops.bytes(), ops.len() * 24);
        ops.push_call(61, &[1; 7]);
        assert_eq!(ops.words.len(), 7);
    }

    #[test]
    fn clear_within_gives_back_room() {
        let mut ops = Ops::default();
        for _ in 0..10_000 {
            ops.push_call(61, &[0; 7]);
        }
        let big = ops.capacity_bytes();
        ops.clear_within(16 * 1024);
        assert!(ops.is_empty());
        assert!(ops.capacity_bytes() < big);
        assert!(ops.capacity_bytes() <= 2 * 16 * 1024);
    }
}
