//! Bounded, deterministic property/fuzz tests for the shader translator's
//! input-facing entry points.
//!
//! This is deliberately *not* a coverage-guided fuzzer and it adds no
//! dependency: a fixed-seed xorshift generator drives small structured
//! corpora (valid containers/code with bounded mutations, plus header fields
//! at their extremes) through every parser/translator entry point that is
//! safely callable on untrusted bytes:
//!
//! * `Container::parse`, `DxilProgram::parse`, `native_programs`
//! * `gfx10::decode` (+ `fields`/`text`), `ir::build`, `structure::structure`
//! * `spill::build`, `resource::track`, `io::raise` (via a parsed program)
//! * `emit::translate` and its variants, and the total (non-`Result`)
//!   helpers `container_digest`, `differs_by_diagnostics`, `learned_takes`,
//!   `live_quad_kills`, `lane_reads`
//!
//! The property under test is the one a hostile or corrupt title shader
//! relies on: every entry point either refuses with a `ShaderError` or
//! returns a value holding its documented invariants. A panic is a test
//! failure (caught only so the failure names the seed, case and input), and
//! the full-pipeline cases run on a worker thread with a per-case deadline
//! so a hang is a test failure too, not a stuck test run. The leaked worker
//! of a hung case cannot block process exit.
//!
//! Bounds (keep them; raise them only with a timing check on a loaded box):
//! inputs are at most a few KiB, code at most 24 dwords, and each test runs
//! at most a few hundred cases. Seeds are fixed, so a failure reproduces
//! byte-for-byte with the printed seed/case. For a longer soak, bump the
//! `CASES` constants locally or run under an external timeout, e.g.
//! `timeout 300 cargo test -p larp-shader --test translator_fuzz`.
//!
//! Nothing here changes translation output: these tests only observe. In
//! particular they must never be "fixed" by making the translator accept a
//! cheaper image or drop RDNA1 support; a refusal is always acceptable.

#[path = "page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;
use page_boundary_input::boundary_container;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use larp_shader::emit;
use larp_shader::gfx10;
use larp_shader::ir::{self, Exit};
use larp_shader::{Container, DxilProgram, FourCC, ShaderError, native_programs};

/// Per-case deadline for the full-pipeline tests. A legitimate case is a
/// <=24-dword program and finishes in milliseconds even in a debug build;
/// ten seconds is headroom for a heavily loaded machine, not a budget.
const CASE_DEADLINE: Duration = Duration::from_secs(10);

/// Deterministic xorshift64* generator. Fixed seeds only: the corpus is
/// part of the test, so it must not drift between runs or machines.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }

    fn word(&mut self) -> u32 {
        self.next_u64() as u32
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.byte()).collect()
    }

    /// Header-field values worth trying: plausible sizes, boundaries of
    /// the parser's own caps, and the extremes that overflow naive
    /// `offset + size` arithmetic or pre-allocation.
    fn extreme_u32(&mut self) -> u32 {
        let (any, small) = (self.word(), self.word() % 512);
        *self.pick(&[
            0,
            1,
            2,
            3,
            4,
            7,
            8,
            12,
            16,
            20,
            24,
            32,
            36,
            64,
            255,
            256,
            257,
            1024,
            4096,
            1 << 20,
            16 << 20,
            (16 << 20) + 1,
            u32::MAX / 2,
            u32::MAX - 8,
            u32::MAX - 1,
            u32::MAX,
            any,
            small,
        ])
    }

    fn extreme_u64(&mut self) -> u64 {
        let (any, small) = (self.next_u64(), self.next_u64() % 512);
        *self.pick(&[
            0,
            1,
            4,
            16,
            24,
            256,
            4096,
            16 << 20,
            (16 << 20) + 1,
            u64::from(u32::MAX),
            u64::MAX / 2,
            u64::MAX - 8,
            u64::MAX,
            any,
            small,
        ])
    }
}

fn hex_prefix(input: &[u8]) -> String {
    let shown = input.len().min(96);
    let mut s = String::with_capacity(shown * 2 + 16);
    for b in &input[..shown] {
        s.push_str(&format!("{b:02x}"));
    }
    if input.len() > shown {
        s.push_str(&format!("..({} bytes)", input.len()));
    }
    s
}

/// Runs `f` in-process; a panic becomes a failure naming the case and the
/// input that caused it. Only for the cheap parsers, whose loops are all
/// bounded by input length or an explicit cap.
fn guard<T>(what: &str, seed: u64, case: usize, input: &[u8], f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => panic!(
            "{what} panicked: seed={seed:#x} case={case} input={}",
            hex_prefix(input)
        ),
    }
}

/// Runs `f` on a worker thread with [`CASE_DEADLINE`]; a panic *or* a hang
/// becomes a failure naming the case and input. For entry points with
/// retry/fixpoint loops (structurisation, lowering), where "never returns"
/// is the failure mode the translator's own guards exist to prevent.
fn guard_timed<T: Send + 'static>(
    what: &str,
    seed: u64,
    case: usize,
    input: &[u8],
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(catch_unwind(AssertUnwindSafe(f)));
    });
    match rx.recv_timeout(CASE_DEADLINE) {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => panic!(
            "{what} panicked: seed={seed:#x} case={case} input={}",
            hex_prefix(input)
        ),
        Err(_) => panic!(
            "{what} did not finish within {CASE_DEADLINE:?} (hang?): \
             seed={seed:#x} case={case} input={}",
            hex_prefix(input)
        ),
    }
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    if let Some(slot) = bytes.get_mut(at..at + 4) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    if let Some(slot) = bytes.get_mut(at..at + 8) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

/// Bounded mutations of a valid input: byte flips, extreme header words,
/// truncation, trailing garbage. Length stays within a few KiB.
fn mutate(rng: &mut Rng, input: &mut Vec<u8>) {
    for _ in 0..1 + rng.below(4) {
        if input.is_empty() {
            input.extend(rng.bytes(8));
            continue;
        }
        match rng.below(6) {
            0 => {
                let at = rng.below(input.len());
                input[at] ^= 1 << rng.below(8);
            }
            1 => {
                let at = rng.below(input.len());
                let any = rng.byte();
                input[at] = *rng.pick(&[0, 1, 0x7f, 0x80, 0xff, any]);
            }
            2 => {
                let at = rng.below(input.len().div_ceil(4)) * 4;
                let value = rng.extreme_u32();
                put_u32(input, at, value);
            }
            3 => {
                let at = rng.below(input.len().div_ceil(8)) * 8;
                let value = rng.extreme_u64();
                put_u64(input, at, value);
            }
            4 => {
                let keep = rng.below(input.len() + 1);
                input.truncate(keep);
            }
            _ => {
                if input.len() < 4096 {
                    let extra = rng.below(64);
                    input.extend(rng.bytes(extra));
                }
            }
        }
    }
}

/// GFX10 words that decode (mostly) and exercise real translator paths:
/// scalar/vector arithmetic, moves, branches, end-of-program. Encodings
/// follow the examples in `gfx10`'s own tests.
const SEED_WORDS: &[u32] = &[
    0xBF81_0000, // s_endpgm
    0xBF80_0000, // s_nop 0
    0xBE80_0300, // s_mov_b32 s0, 0 (inline constant source)
    0x8000_0000, // s_add_u32 s0, s0, s0
    0x0600_0200, // v_add_f32 v0, v0, v1
    0x0E00_0200, // v_mul_f32 v0, v0, v1
    0x7E00_0200, // v_mov_b32 v0, v0
    0x7E00_02FF, // v_mov_b32 v0, literal (next dword)
    0xBF85_0000, // s_cbranch_scc1 +0
    0xBF82_0000, // s_branch +0
    0xBF8C_0000, // s_cbranch_execz +0 (approx.; name checked by decoder)
    0x0000_0000,
    0xFFFF_FFFF,
];

/// A small program: seed words, random words and small-delta branches,
/// usually terminated, sometimes truncated mid-instruction.
fn random_code(rng: &mut Rng) -> Vec<u8> {
    let words = 1 + rng.below(24);
    let mut code: Vec<u32> = Vec::with_capacity(words + 1);
    for _ in 0..words {
        code.push(match rng.below(10) {
            0..=4 => *rng.pick(SEED_WORDS),
            5..=6 => {
                // Conditional/unconditional branch with a small delta, so
                // targets land inside (or just outside) the program.
                let base = *rng.pick(&[0xBF82_0000u32, 0xBF84_0000, 0xBF85_0000, 0xBF88_0000]);
                base | (rng.below(17) as u32).wrapping_sub(8) & 0xFFFF
            }
            7 => {
                // VOP1 with a random opcode/register: literal and SDWA/DPP
                // forms included via the source field.
                0x7E00_0000
                    | (rng.below(64) as u32) << 17
                    | (rng.below(0x80) as u32) << 9
                    | rng.below(512) as u32
            }
            _ => rng.word(),
        });
    }
    if rng.chance(4, 5) {
        code.push(0xBF81_0000); // s_endpgm
    }
    let mut bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    if rng.chance(1, 8) && !bytes.is_empty() {
        // Truncate, possibly to a non-multiple of four.
        let keep = rng.below(bytes.len());
        bytes.truncate(keep);
    }
    bytes
}

/// A valid compute container whose program is `code` (dwords).
fn container_of(code_words: &[u32]) -> Vec<u8> {
    boundary_container(code_words, 8, 4 << 1, [1, 1, 1])
}

fn seed_container() -> Vec<u8> {
    container_of(&[0x0600_0200, 0x0E00_0200, 0xBF81_0000])
}

fn check_container_invariants(input: &[u8], c: &Container) {
    assert!(c.size <= input.len(), "size past input");
    assert_eq!(c.raw.len(), c.size);
    assert_eq!(&c.raw[..4], b"DXBC");
    assert!(c.parts.len() <= 256, "part cap");
    for part in &c.parts {
        assert!(part.offset + 8 <= c.size, "part header inside container");
        assert!(
            part.offset + 8 + part.data.len() <= c.size,
            "part data inside container"
        );
        assert_eq!(
            &c.raw[part.offset + 8..part.offset + 8 + part.data.len()],
            part.data,
            "part data is the container bytes it claims"
        );
    }
}

fn check_dxil_invariants(part: &[u8], p: &DxilProgram) {
    assert_eq!(&p.bitcode[..4], &[0x42, 0x43, 0xC0, 0xDE], "LLVM magic");
    let total = 24 + p.prefix.len() + p.bitcode.len() + p.trailer.len();
    assert!(total <= part.len(), "prefix+bitcode+trailer within part");
    assert_eq!(
        p.is_standard_layout(),
        p.prefix.is_empty() && p.trailer.is_empty()
    );
    let extras = p.xbox_extras();
    assert_eq!(extras.xdat, p.prefix.starts_with(b"XDAT"));
    assert_eq!(extras.xbop, p.trailer.windows(4).any(|w| w == b"xbop"));
}

#[test]
fn dxbc_parser_never_panics_and_holds_invariants() {
    const SEED: u64 = 0xD3BC_0001;
    let mut rng = Rng::new(SEED);
    let valid = seed_container();
    for case in 0..600 {
        let mut input = match case % 3 {
            0 => {
                let len = rng.below(512);
                rng.bytes(len)
            }
            1 => {
                // Structured header, hostile fields.
                let len = 64 + rng.below(256);
                let mut b = rng.bytes(len);
                b[..4].copy_from_slice(b"DXBC");
                put_u32(&mut b, 0x18, rng.extreme_u32()); // total size
                put_u32(&mut b, 0x1C, rng.extreme_u32()); // part count
                for i in 0..4 {
                    put_u32(&mut b, 0x20 + 4 * i, rng.extreme_u32());
                }
                b
            }
            _ => {
                let mut b = valid.clone();
                mutate(&mut rng, &mut b);
                b
            }
        };
        if case % 7 == 0 && input.len() >= 4 {
            input[..4].copy_from_slice(b"DXBC");
        }
        let parsed = guard("Container::parse", SEED, case, &input, || {
            Container::parse(&input)
        });
        if let Ok(c) = parsed {
            check_container_invariants(&input, &c);
            // Deterministic: parsing again yields the same parts.
            let again = Container::parse(&input).expect("second parse");
            assert_eq!(again.size, c.size);
            assert_eq!(again.parts.len(), c.parts.len());
            for (a, b) in again.parts.iter().zip(&c.parts) {
                assert_eq!((a.fourcc, a.offset, a.data), (b.fourcc, b.offset, b.data));
            }
            // Trailing garbage past the declared size changes nothing.
            let mut extended = input.clone();
            extended.extend_from_slice(&[0xA5; 13]);
            let c2 = Container::parse(&extended).expect("parse with trailing bytes");
            assert_eq!((c2.size, c2.parts.len()), (c.size, c.parts.len()));
            // Every proper truncation of the declared container refuses.
            for keep in [0, 4, 0x1F, c.size / 2, c.size - 1] {
                if keep < c.size {
                    assert!(
                        Container::parse(&input[..keep]).is_err(),
                        "truncation to {keep} of {} accepted",
                        c.size
                    );
                }
            }
        }
    }
}

#[test]
fn dxil_parser_never_panics_and_holds_invariants() {
    const SEED: u64 = 0xD311_0002;
    let mut rng = Rng::new(SEED);
    for case in 0..600 {
        let len = 24 + rng.below(256);
        let mut part = rng.bytes(len);
        // Bias towards the magic checks so deeper fields get exercised.
        if rng.chance(3, 4) {
            part[8..12].copy_from_slice(b"DXIL");
        }
        if rng.chance(1, 2) {
            let dwords = (part.len() / 4) as u32;
            put_u32(&mut part, 4, dwords);
        } else {
            put_u32(&mut part, 4, rng.extreme_u32());
        }
        put_u32(&mut part, 0, rng.word()); // kind + shader model
        put_u32(&mut part, 12, rng.word()); // dxil version
        let offset = if rng.chance(1, 2) {
            *rng.pick(&[0u32, 8, 16, 24, 32, 64])
        } else {
            rng.extreme_u32()
        };
        put_u32(&mut part, 16, offset);
        let len = if rng.chance(1, 2) {
            rng.below(128) as u32
        } else {
            rng.extreme_u32()
        };
        put_u32(&mut part, 20, len);
        if rng.chance(3, 4) {
            let start = 8 + offset as usize;
            if start + 4 <= part.len() {
                part[start..start + 4].copy_from_slice(&[0x42, 0x43, 0xC0, 0xDE]);
            }
        }
        if rng.chance(1, 4) && part.len() > 28 {
            part[24..28].copy_from_slice(b"XDAT");
        }
        let parsed = guard("DxilProgram::parse", SEED, case, &part, || {
            DxilProgram::parse(&part)
        });
        if let Ok(p) = parsed {
            check_dxil_invariants(&part, &p);
            let again = DxilProgram::parse(&part).expect("second parse");
            assert_eq!(
                (again.kind, again.shader_model, again.bitcode),
                (p.kind, p.shader_model, p.bitcode)
            );
        }
    }
}

#[test]
fn native_programs_xdat_xbch_never_panics() {
    const SEED: u64 = 0xA7E5_0003;
    let mut rng = Rng::new(SEED);
    let valid = seed_container();
    let valid_part = Container::parse(&valid)
        .expect("seed container")
        .part(FourCC::DXIL)
        .expect("DXIL part")
        .data
        .to_vec();
    for case in 0..400 {
        let part = match case % 4 {
            0 => {
                let len = rng.below(512);
                rng.bytes(len)
            }
            1 => {
                // XDAT table with hostile entries pointing at a hostile
                // XBCH header: counts, offsets, packed/unpacked sizes.
                let len = 256 + rng.below(256);
                let mut b = rng.bytes(len);
                b[0x18..0x1C].copy_from_slice(b"XDAT");
                let count = if rng.chance(1, 2) {
                    rng.below(4) as u32
                } else {
                    rng.extreme_u32()
                };
                put_u32(&mut b, 0x1C, count);
                for i in 0..3 {
                    let at = 0x18 + 12 + 12 * i;
                    let any = rng.word();
                    put_u32(&mut b, at, *rng.pick(&[0x0du32, 0x07, 0x0a, any]));
                    put_u32(&mut b, at + 4, rng.extreme_u32());
                    put_u32(&mut b, at + 8, rng.extreme_u32());
                }
                // A plausible XBCH header somewhere in reach.
                let blob = 0x18 + 12 + 36;
                if blob + 24 <= b.len() {
                    b[blob..blob + 4].copy_from_slice(b"XBCH");
                    put_u32(&mut b, blob + 4, *rng.pick(&[3u32, 0, u32::MAX]));
                    put_u64(&mut b, blob + 8, rng.extreme_u64());
                    put_u64(&mut b, blob + 16, rng.extreme_u64());
                    if rng.chance(1, 2) {
                        put_u32(&mut b, 0x18 + 12, 0x0d);
                        put_u32(&mut b, 0x18 + 16, blob as u32);
                        let available = (b.len() - blob) as u32;
                        put_u32(&mut b, 0x18 + 20, available);
                        put_u32(&mut b, 0x1C, 1);
                    }
                }
                b
            }
            2 => {
                // Valid zlib of a hostile FSSM payload, reached through the
                // real XDAT/XBCH framing of the seed container's part with
                // only the compressed stream swapped is complex; instead
                // mutate the valid part (below) and here feed random bytes
                // that at least inflate: reuse the valid part but corrupt
                // the stream region.
                let mut b = valid_part.clone();
                mutate(&mut rng, &mut b);
                b
            }
            _ => {
                let mut b = valid_part.clone();
                mutate(&mut rng, &mut b);
                b
            }
        };
        let parsed = guard("native_programs", SEED, case, &part, || {
            native_programs(&part)
        });
        if let Ok(programs) = parsed {
            for p in &programs {
                assert!(p.vgprs <= 256, "VGPR cap from the record");
                // patched_code indexes the code by the export patches;
                // the parser validated them, so this must not panic and
                // must keep the code's length.
                let patched = guard("patched_code", SEED, case, &part, || p.patched_code());
                assert_eq!(patched.len(), p.code.len());
            }
            let again = native_programs(&part).expect("second parse");
            assert_eq!(again, programs, "deterministic");
        }
    }
}

fn check_ir_invariants(code: &[u8], p: &ir::Program) {
    assert!(!p.blocks.is_empty(), "at least the entry block");
    assert_eq!(p.blocks[0].offset, 0, "block 0 is the entry");
    assert!(p.blocks[0].preds.is_empty(), "no branch to the entry");
    for (b, block) in p.blocks.iter().enumerate() {
        for &pred in &block.preds {
            assert!(pred < p.blocks.len(), "pred in range");
            assert!(
                p.blocks[pred].exit.successors().contains(&b),
                "pred {pred} really jumps to {b}"
            );
        }
        for &succ in block.exit.successors().iter() {
            assert!(succ < p.blocks.len(), "successor in range");
            assert!(
                p.blocks[succ].preds.contains(&b),
                "successor {succ} lists {b} as a pred"
            );
        }
        for phi in &block.phis {
            assert_eq!(phi.args.len(), block.preds.len(), "one phi arg per pred");
        }
        for inst in &block.insts {
            assert!(inst.machine.offset < code.len(), "inst inside code");
            assert_eq!(inst.machine.offset % 4, 0);
        }
        if let Exit::Branch { taken, not_taken } = block.exit {
            assert!(taken < p.blocks.len() && not_taken < p.blocks.len());
        }
    }
}

#[test]
fn gfx10_decode_and_ir_never_panic_and_hold_invariants() {
    const SEED: u64 = 0x6F10_0004;
    let mut rng = Rng::new(SEED);
    // Degenerate inputs refuse cleanly rather than panicking.
    assert!(gfx10::decode(&[]).is_err());
    assert!(gfx10::decode(&[0x00]).is_err());
    assert!(gfx10::decode(&[0x00, 0x00, 0x00]).is_err());
    assert!(ir::build(&[], false, 8).is_err());
    for case in 0..500 {
        let code = random_code(&mut rng);
        let decoded = guard("gfx10::decode", SEED, case, &code, || gfx10::decode(&code));
        if let Ok(list) = &decoded {
            let mut prev_end = 0;
            for inst in list {
                assert_eq!(inst.offset % 4, 0);
                assert!(inst.offset >= prev_end, "sorted and non-overlapping");
                assert!(!inst.words.is_empty());
                let end = inst.offset + 4 * inst.words.len();
                assert!(end <= code.len(), "instruction inside code");
                for (i, w) in inst.words.iter().enumerate() {
                    let at = inst.offset + 4 * i;
                    assert_eq!(
                        *w,
                        u32::from_le_bytes(code[at..at + 4].try_into().unwrap()),
                        "words are the code bytes at the offset"
                    );
                }
                prev_end = end;
                // Field decoding and disassembly are total over decoded
                // instructions, in either wave size.
                for wave64 in [false, true] {
                    let _ = guard("Instruction::fields", SEED, case, &code, || {
                        inst.fields(wave64)
                    });
                    let text = guard("Instruction::text", SEED, case, &code, || inst.text(wave64));
                    assert!(!text.is_empty());
                }
            }
            let again = gfx10::decode(&code).expect("second decode");
            assert_eq!(&again, list, "deterministic");
        }
        for wave64 in [false, true] {
            let vgprs = *rng.pick(&[0u16, 1, 4, 8, 32, 64, 255, 256]);
            let built = guard("ir::build", SEED, case, &code, || {
                ir::build(&code, wave64, vgprs)
            });
            if let Ok(p) = &built {
                check_ir_invariants(&code, p);
                let again = ir::build(&code, wave64, vgprs).expect("second build");
                assert_eq!(&again, p, "deterministic");
                // Structurisation of a built program: refuse or return,
                // never panic. (Hang risk is covered by the timed
                // pipeline test; these programs are <=24 dwords.)
                let _ = guard("structure::structure", SEED, case, &code, || {
                    larp_shader::structure::structure(p)
                });
                let _ = guard("live_quad_sources", SEED, case, &code, || {
                    larp_shader::structure::live_quad_sources(p)
                });
            }
        }
    }
}

#[test]
fn ir_build_vgprs_edge_values() {
    // `vgprs` bounds M0-relative access (`v_movrels_b32` names every VGPR
    // from its base up to `vgprs`); the native parser caps it at 256, but
    // `ir::build` is public and takes a u16. Edge values must refuse or
    // return, never panic or run away.
    const SEED: u64 = 0x1649_0005;
    // v_movrels_b32 v3, v2 ; s_endpgm
    let movrel: u32 = 0x7E00_0000 | 3 << 17 | 0x43 << 9 | (256 + 2);
    let code: Vec<u8> = [movrel, 0xBF81_0000]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    for (case, vgprs) in [0u16, 1, 2, 3, 255, 256, 257, 512, 4096, u16::MAX]
        .into_iter()
        .enumerate()
    {
        for wave64 in [false, true] {
            let input = code.clone();
            let _ = guard_timed("ir::build vgprs edge", SEED, case, &code, move || {
                ir::build(&input, wave64, vgprs).map(|p| p.blocks.len())
            });
        }
    }
}

/// One full-pipeline case over a mutated-code container. Returns a summary
/// (not the shader) so the worker thread sends back something small.
fn pipeline_case(container: Vec<u8>, variant: usize, check_determinism: bool) -> String {
    // Total helpers first: they parse internally and must never panic.
    let _ = emit::container_digest(&container);
    let _ = emit::differs_by_diagnostics(&container);
    let _ = emit::learned_takes(&container);
    let _ = emit::live_quad_kills(&container);
    let _ = emit::lane_reads(&container);

    // The stages `translate` runs, called directly where safely possible.
    if let Ok(c) = Container::parse(&container)
        && let Some(part) = c.part(FourCC::DXIL)
        && let Ok(programs) = native_programs(part.data)
    {
        for native in &programs {
            if let Ok(p) = larp_shader::spill::build(native) {
                let st = larp_shader::structure::structure(&p);
                let _ = larp_shader::resource::track(
                    &p,
                    &native.layout,
                    native.stage,
                    st.as_ref().ok(),
                );
                let _ = larp_shader::io::raise(&p, native);
            }
            let _ = larp_shader::spill::is_spilled(native);
        }
    }

    let result = match variant % 5 {
        0 => emit::translate(&container),
        1 => emit::translate_quad_masked(&container),
        2 => emit::translate_mesh_records(&container),
        3 => emit::quad_mask_ps(&container),
        _ => emit::translate_leaving_at_kills(&container),
    };
    match result {
        Ok(shader) => {
            // A translated shader is a well-formed DXBC container with a
            // DXIL part, and its user-data size is root-constant shaped.
            let c = Container::parse(&shader.dxil).expect("translated container parses");
            assert!(c.part(FourCC::DXIL).is_some(), "translated DXIL part");
            assert_eq!(shader.user_data_dwords() % 4, 0);
            if check_determinism && variant % 5 == 0 {
                let again = emit::translate(&container).expect("second translate");
                assert_eq!(again, shader, "translation is deterministic");
            }
            format!("ok stage={:?} dxil={}B", shader.stage, shader.dxil.len())
        }
        Err(e) => format!("err {e}"),
    }
}

#[test]
fn translator_pipeline_mutated_code_bounded() {
    const SEED: u64 = 0x7A15_0006;
    let mut rng = Rng::new(SEED);
    let mut translated = 0usize;
    for case in 0..160 {
        // Every 16th case is a known-good program (the shape
        // `tests/scalar_scc.rs` translates: scalar add, select, moves,
        // global store, endpgm), so the corpus provably reaches
        // successful translation and not only the refusal paths.
        let code = if case % 16 == 0 {
            [
                0x8104_0100u32, // s_add_i32 s4, s0, s1
                0x8505_8081, // s_cselect_b32 s5, 1, 0
                0x7E00_0202, // v_mov_b32 v0, s2
                0x7E02_0203, // v_mov_b32 v1, s3
                0x7E04_0205, // v_mov_b32 v2, s5
                0xDC70_8000, // global_store_dword v[0:1], v2, off
                0x007D_0200,
                0xBF81_0000, // s_endpgm
            ]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect()
        } else {
            random_code(&mut rng)
        };
        let words: Vec<u32> = code
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let container = container_of(&words);
        let case_input = container.clone();
        let summary = guard_timed(
            "translate mutated code",
            SEED,
            case,
            &container,
            move || pipeline_case(case_input, case, case % 8 == 0),
        );
        if summary.starts_with("ok") {
            translated += 1;
        }
    }
    // The known-good cases above must actually translate; otherwise the
    // corpus only tests the refusal paths.
    assert!(translated > 0, "corpus never translated successfully");
}

#[test]
fn translator_entry_points_mutated_container_bounded() {
    const SEED: u64 = 0xC047_0007;
    let mut rng = Rng::new(SEED);
    let valid = seed_container();
    for case in 0..160 {
        let mut container = valid.clone();
        mutate(&mut rng, &mut container);
        let case_input = container.clone();
        let summary = guard_timed(
            "translate mutated container",
            SEED,
            case,
            &container,
            move || pipeline_case(case_input, case, false),
        );
        let _ = summary;
    }
}

#[test]
fn truncations_of_valid_container_refuse_cleanly() {
    const SEED: u64 = 0x7E11_0008;
    let valid = seed_container();
    let full = Container::parse(&valid).expect("seed container");
    assert_eq!(full.size, valid.len());
    let part = full.part(FourCC::DXIL).expect("DXIL part").data.to_vec();
    for keep in 0..valid.len() {
        let cut = &valid[..keep];
        assert!(
            guard("Container::parse truncation", SEED, keep, cut, || {
                Container::parse(cut)
            })
            .is_err(),
            "container truncation to {keep} accepted"
        );
        // translate refuses at the container parse, so this stays cheap.
        assert!(
            guard("translate truncation", SEED, keep, cut, || {
                emit::translate(cut)
            })
            .is_err(),
            "translate of truncation to {keep} accepted"
        );
    }
    for keep in 0..part.len() {
        let cut = &part[..keep];
        assert!(
            guard("DxilProgram::parse truncation", SEED, keep, cut, || {
                DxilProgram::parse(cut)
            })
            .is_err(),
            "DXIL truncation to {keep} accepted"
        );
        // native_programs may legitimately return empty (no XDAT yet) but
        // must never panic and must be deterministic.
        let a = guard("native_programs truncation", SEED, keep, cut, || {
            native_programs(cut)
        });
        let b = native_programs(cut);
        assert_eq!(
            a.as_ref().map(|v| v.len()),
            b.as_ref().map(|v| v.len()),
            "deterministic at truncation {keep}"
        );
    }
}

#[test]
fn extreme_header_fields_refuse_without_allocating() {
    // Each of these names an absurd size/count/offset. All must refuse
    // promptly: no pre-allocation by the declared size, no overflow.
    let started = Instant::now();
    let valid = seed_container();

    let mut b = valid.clone();
    put_u32(&mut b, 0x18, u32::MAX); // container total size
    assert!(matches!(
        Container::parse(&b),
        Err(ShaderError::Malformed(_))
    ));
    let mut b = valid.clone();
    put_u32(&mut b, 0x1C, u32::MAX); // part count
    assert!(Container::parse(&b).is_err());
    let mut b = valid.clone();
    put_u32(&mut b, 0x20, u32::MAX - 4); // part offset
    assert!(Container::parse(&b).is_err());

    // DXIL part fields (part data starts at 44 in the seed container:
    // header 32 + offset table 4 + part header 8).
    let part_at = 44;
    for (at, value) in [
        (4, u32::MAX),       // program size in dwords
        (16, u32::MAX),      // bitcode offset
        (20, u32::MAX),      // bitcode size
        (16, u32::MAX - 16), // offset + len overflow territory
    ] {
        let mut b = valid.clone();
        put_u32(&mut b, part_at + at, value);
        let c = Container::parse(&b).expect("container still parses");
        let part = c.part(FourCC::DXIL).expect("DXIL part").data;
        assert!(
            DxilProgram::parse(part).is_err(),
            "field at {at}={value:#x}"
        );
    }

    // XDAT / XBCH fields in the DXIL part: XDAT at part+24, its single
    // entry at part+36, the XBCH blob at part+48.
    let xdat = part_at + 24;
    let mut b = valid.clone();
    put_u32(&mut b, xdat + 4, u32::MAX); // XDAT entry count
    let c = Container::parse(&b).expect("container");
    assert!(native_programs(c.part(FourCC::DXIL).unwrap().data).is_err());

    for (at, value) in [
        (16, u32::MAX), // entry offset
        (20, u32::MAX), // entry size
    ] {
        let mut b = valid.clone();
        put_u32(&mut b, xdat + at, value);
        let c = Container::parse(&b).expect("container");
        assert!(
            native_programs(c.part(FourCC::DXIL).unwrap().data).is_err(),
            "XDAT entry field at {at}"
        );
    }

    let xbch = part_at + 48;
    for (at, value) in [
        (8, u64::MAX),        // packed size
        (16, u64::MAX),       // unpacked size
        (16, (16 << 20) + 1), // unpacked just past the cap
        (16, 16 << 20),       // unpacked at the cap, stream far shorter
    ] {
        let mut b = valid.clone();
        put_u64(&mut b, xbch + at, value);
        let c = Container::parse(&b).expect("container");
        assert!(
            native_programs(c.part(FourCC::DXIL).unwrap().data).is_err(),
            "XBCH field at {at}={value:#x}"
        );
    }

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "extreme fields took {:?}: allocation or scan by declared size?",
        started.elapsed()
    );
}

#[test]
fn total_helpers_never_panic_on_random_bytes() {
    const SEED: u64 = 0x707A_0009;
    let mut rng = Rng::new(SEED);
    for case in 0..300 {
        let len = rng.below(1024);
        let mut input = rng.bytes(len);
        if case % 3 == 0 && input.len() >= 4 {
            input[..4].copy_from_slice(b"DXBC");
        }
        guard("total helpers", SEED, case, &input, || {
            let _ = emit::container_digest(&input);
            let _ = emit::differs_by_diagnostics(&input);
            let _ = emit::learned_takes(&input);
            let _ = emit::live_quad_kills(&input);
            let _ = emit::lane_reads(&input);
            let _ = larp_shader::bvh::vertex_map(rng_word(case));
        });
        // container_digest is a pure function of the bytes past the header.
        assert_eq!(
            emit::container_digest(&input),
            emit::container_digest(&input)
        );
    }
}

fn rng_word(case: usize) -> u32 {
    // Deterministic spread of u32s without disturbing the caller's stream.
    (case as u32).wrapping_mul(0x9E37_79B1).rotate_left(13)
}
