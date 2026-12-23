//! Title threads that turn in a loop without an end, and the way out of one kind of it.
//!
//! The title keeps much of its state in open hash tables of 16-slot groups. Where its code takes
//! for granted that a key is in the table it looks at group after group until it finds it, and
//! does not stop at a free slot: 175 such loops are in the 1.0.2.1 build. A key that is
//! *not* there (an object drawn for one more frame after its entry went) turns its thread in that
//! loop for good. If the frame waits for the thread, no frame begins again and the title's own
//! watchdog ends the game half a minute later. Two such places are known by name (the view finish
//! job and the tint lookup, `apps/larp/src/hooks.rs`) and have an end of their own; this is for
//! the others.
//!
//! [`free_probes`] looks for threads that use a whole processor inside the title's code and runs
//! the code they stand in on a copy of their registers ([`Machine`]), reading the title's memory
//! and writing none. Only when that comes back to the very state it was in, having called nothing
//! and written nothing ([`endless`]), is the loop known to have no end. The thread is then let
//! out of it by the way the code itself leaves the loop, as if the first occupied slot had been
//! the one looked for ([`way_out`]): the value of another entry of the same table is used once,
//! where the game would have ended. Everything else is only told.

use iced_x86::{ConditionCode, Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};

/// The registers a probe loop uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Regs {
    /// rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8 to r15.
    pub gpr: [u64; 16],
    pub xmm: [u128; 16],
    pub rip: u64,
    zf: bool,
    cf: bool,
    sf: bool,
    of: bool,
}

const CF: u32 = 1;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;

impl Regs {
    fn with_flags(mut self, eflags: u32) -> Regs {
        (self.zf, self.cf) = (eflags & ZF != 0, eflags & CF != 0);
        (self.sf, self.of) = (eflags & SF != 0, eflags & OF != 0);
        self
    }

    fn flags(&self, eflags: u32) -> u32 {
        let bit = |on: bool, bit: u32| if on { bit } else { 0 };
        eflags & !(ZF | CF | SF | OF) | bit(self.zf, ZF) | bit(self.cf, CF) | bit(self.sf, SF) | bit(self.of, OF)
    }
}

/// Reads memory; false where there is none.
type Read<'a> = &'a dyn Fn(u64, &mut [u8]) -> bool;

/// Runs code on [`Regs`]: the plain integer instructions and the few vector ones a table lookup is
/// made of. Memory is only read; an instruction it does not know, a write or a call ends it.
struct Machine<'a> {
    read: Read<'a>,
    decoded: std::collections::HashMap<u64, Instruction>,
}

fn low(value: u64, size: usize) -> u64 {
    if size >= 8 { value } else { value & ((1 << (size * 8)) - 1) }
}

fn signed(value: u64, size: usize) -> i64 {
    let shift = 64 - size as u32 * 8;
    ((value << shift) as i64) >> shift
}

impl<'a> Machine<'a> {
    fn new(read: Read<'a>) -> Self {
        Self { read, decoded: std::collections::HashMap::new() }
    }

    fn at(&mut self, rip: u64) -> Option<Instruction> {
        if let Some(i) = self.decoded.get(&rip) {
            return Some(*i);
        }
        let mut bytes = [0u8; 15];
        // (The end of the image may cut the last ones short.)
        if !(self.read)(rip, &mut bytes) {
            return None;
        }
        let i = Decoder::with_ip(64, &bytes, rip, DecoderOptions::NONE).decode();
        if i.is_invalid() {
            return None;
        }
        self.decoded.insert(rip, i);
        Some(i)
    }

    fn register(r: &Regs, reg: Register) -> Option<u64> {
        // (ah, bh, ch and dh are not in these loops.)
        if matches!(reg, Register::AH | Register::BH | Register::CH | Register::DH) || !reg.is_gpr() {
            return None;
        }
        Some(low(r.gpr[reg.full_register().number()], reg.size()))
    }

    fn set(r: &mut Regs, reg: Register, value: u64) -> Option<()> {
        if matches!(reg, Register::AH | Register::BH | Register::CH | Register::DH) || !reg.is_gpr() {
            return None;
        }
        let at = &mut r.gpr[reg.full_register().number()];
        *at = match reg.size() {
            8 => value,
            4 => low(value, 4),
            size => *at & !low(u64::MAX, size) | low(value, size),
        };
        Some(())
    }

    fn address(r: &Regs, i: &Instruction) -> Option<u64> {
        if i.segment_prefix() != Register::None {
            return None;
        }
        if i.is_ip_rel_memory_operand() {
            return Some(i.ip_rel_memory_address());
        }
        let part = |reg: Register| if reg == Register::None { Some(0) } else { Self::register(r, reg) };
        let at = part(i.memory_base())?
            .wrapping_add(part(i.memory_index())?.wrapping_mul(u64::from(i.memory_index_scale())))
            .wrapping_add(i.memory_displacement64());
        Some(at)
    }

    /// Operand `n` as an integer.
    fn operand(&self, r: &Regs, i: &Instruction, n: u32) -> Option<(u64, usize)> {
        match i.op_kind(n) {
            OpKind::Register => Some((Self::register(r, i.op_register(n))?, i.op_register(n).size())),
            OpKind::Memory => {
                let size = i.memory_size().size();
                let mut bytes = [0u8; 8];
                if size == 0 || size > 8 || !(self.read)(Self::address(r, i)?, &mut bytes[..size]) {
                    return None;
                }
                Some((u64::from_le_bytes(bytes), size))
            }
            _ => {
                let size = if i.op_kind(0) == OpKind::Register { i.op_register(0).size() } else { i.memory_size().size() };
                Some((low(i.try_immediate(n).ok()?, size), size))
            }
        }
    }

    /// Operand `n` as 16 bytes.
    fn vector(&self, r: &Regs, i: &Instruction, n: u32) -> Option<u128> {
        match i.op_kind(n) {
            OpKind::Register if i.op_register(n).is_xmm() => r.xmm.get(i.op_register(n).number()).copied(),
            OpKind::Memory if i.memory_size().size() == 16 => {
                let mut bytes = [0u8; 16];
                (self.read)(Self::address(r, i)?, &mut bytes).then(|| u128::from_le_bytes(bytes))
            }
            _ => None,
        }
    }

    fn sums(r: &mut Regs, a: u64, b: u64, size: usize, minus: bool, carry: bool) -> u64 {
        let (a, b) = (low(a, size), low(b, size));
        let sum = low(if minus { a.wrapping_sub(b) } else { a.wrapping_add(b) }, size);
        let (sa, sb, ss) = (signed(a, size) < 0, signed(b, size) < 0, signed(sum, size) < 0);
        if carry {
            r.cf = if minus { a < b } else { sum < a };
        }
        (r.zf, r.sf) = (sum == 0, ss);
        r.of = if minus { sa != sb && ss != sa } else { sa == sb && ss != sa };
        sum
    }

    fn logic(r: &mut Regs, value: u64, size: usize) -> u64 {
        let value = low(value, size);
        (r.zf, r.sf, r.cf, r.of) = (value == 0, signed(value, size) < 0, false, false);
        value
    }

    fn holds(r: &Regs, c: ConditionCode) -> bool {
        match c {
            ConditionCode::o => r.of,
            ConditionCode::no => !r.of,
            ConditionCode::b => r.cf,
            ConditionCode::ae => !r.cf,
            ConditionCode::e => r.zf,
            ConditionCode::ne => !r.zf,
            ConditionCode::be => r.cf || r.zf,
            ConditionCode::a => !r.cf && !r.zf,
            ConditionCode::s => r.sf,
            ConditionCode::ns => !r.sf,
            ConditionCode::l => r.sf != r.of,
            ConditionCode::ge => r.sf == r.of,
            ConditionCode::le => r.zf || r.sf != r.of,
            ConditionCode::g => !r.zf && r.sf == r.of,
            _ => false,
        }
    }

    /// Runs the instruction at `r.rip`; `None` where this cannot.
    fn step(&mut self, r: &mut Regs) -> Option<()> {
        let i = self.at(r.rip)?;
        let mut next = i.next_ip();
        // Nothing is written but registers.
        let writes = !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Nop) &&
             i.op_count() > 0 && i.op_kind(0) == OpKind::Memory;
        if writes || i.has_lock_prefix() || i.has_rep_prefix() && i.mnemonic() != Mnemonic::Pause {
            return None;
        }
        match i.flow_control() {
            FlowControl::Next => {}
            FlowControl::UnconditionalBranch => {
                r.rip = i.near_branch_target();
                return Some(());
            }
            FlowControl::ConditionalBranch if i.condition_code() != ConditionCode::None && i.is_jcc_short_or_near() => {
                if Self::holds(r, i.condition_code()) {
                    next = i.near_branch_target();
                }
                r.rip = next;
                return Some(());
            }
            _ => return None,
        }
        let to = i.op0_register();
        match i.mnemonic() {
            Mnemonic::Nop | Mnemonic::Pause => {}
            Mnemonic::Mov | Mnemonic::Movzx => {
                let (v, _) = self.operand(r, &i, 1)?;
                Self::set(r, to, v)?;
            }
            Mnemonic::Movsx | Mnemonic::Movsxd => {
                let (v, size) = self.operand(r, &i, 1)?;
                Self::set(r, to, signed(v, size) as u64)?;
            }
            Mnemonic::Lea => {
                let at = Self::address(r, &i)?;
                Self::set(r, to, at)?;
            }
            Mnemonic::Add | Mnemonic::Sub | Mnemonic::Cmp => {
                let ((a, size), (b, _)) = (self.operand(r, &i, 0)?, self.operand(r, &i, 1)?);
                let minus = i.mnemonic() != Mnemonic::Add;
                let sum = Self::sums(r, a, b, size, minus, true);
                if i.mnemonic() != Mnemonic::Cmp {
                    Self::set(r, to, sum)?;
                }
            }
            Mnemonic::Inc | Mnemonic::Dec => {
                let (a, size) = self.operand(r, &i, 0)?;
                let sum = Self::sums(r, a, 1, size, i.mnemonic() == Mnemonic::Dec, false);
                Self::set(r, to, sum)?;
            }
            Mnemonic::And | Mnemonic::Or | Mnemonic::Xor | Mnemonic::Test => {
                let ((a, size), (b, _)) = (self.operand(r, &i, 0)?, self.operand(r, &i, 1)?);
                let value = match i.mnemonic() {
                    Mnemonic::Or => a | b,
                    Mnemonic::Xor => a ^ b,
                    _ => a & b,
                };
                let value = Self::logic(r, value, size);
                if i.mnemonic() != Mnemonic::Test {
                    Self::set(r, to, value)?;
                }
            }
            Mnemonic::Shl | Mnemonic::Shr => {
                let ((a, size), (by, _)) = (self.operand(r, &i, 0)?, self.operand(r, &i, 1)?);
                let by = by as u32 & if size == 8 { 63 } else { 31 };
                if by != 0 {
                    let left = i.mnemonic() == Mnemonic::Shl;
                    let value = if left { a << by } else { a >> by };
                    // (Carry as the last bit out; overflow is left alone: nothing asks for it.)
                    let out = if left { (size as u32 * 8).checked_sub(by).is_some_and(|n| a >> n & 1 != 0) } else { a >> (by - 1) & 1 != 0 };
                    let value = Self::logic(r, value, size);
                    r.cf = out;
                    Self::set(r, to, value)?;
                }
            }
            Mnemonic::Imul if i.op_count() >= 2 => {
                let last = i.op_count() - 1;
                let ((a, size), (b, _)) = (self.operand(r, &i, last - 1)?, self.operand(r, &i, last)?);
                let b = if i.op_kind(last) == OpKind::Memory || i.op_kind(last) == OpKind::Register {
                    b
                } else {
                    i.try_immediate(last).ok()?
                };
                Self::set(r, to, a.wrapping_mul(b) & low(u64::MAX, size))?;
            }
            Mnemonic::Tzcnt => {
                let (a, size) = self.operand(r, &i, 1)?;
                let n = if a == 0 { size as u32 * 8 } else { a.trailing_zeros() };
                (r.cf, r.zf) = (a == 0, n == 0);
                Self::set(r, to, u64::from(n))?;
            }
            Mnemonic::Bsf => {
                let (a, _) = self.operand(r, &i, 1)?;
                r.zf = a == 0;
                if a != 0 {
                    Self::set(r, to, u64::from(a.trailing_zeros()))?;
                }
            }
            Mnemonic::Blsr => {
                let (a, size) = self.operand(r, &i, 1)?;
                let value = Self::logic(r, a & a.wrapping_sub(1), size);
                r.cf = a == 0;
                Self::set(r, to, value)?;
            }
            Mnemonic::Vmovdqa | Mnemonic::Vmovdqu | Mnemonic::Vmovaps | Mnemonic::Vmovups if to.is_xmm() => {
                r.xmm[to.number()] = self.vector(r, &i, 1)?;
            }
            Mnemonic::Vpcmpeqb if to.is_xmm() => {
                let (a, b) = (self.vector(r, &i, 1)?.to_le_bytes(), self.vector(r, &i, 2)?.to_le_bytes());
                r.xmm[to.number()] = u128::from_le_bytes(std::array::from_fn(|n| if a[n] == b[n] { 0xFF } else { 0 }));
            }
            Mnemonic::Vpmovmskb if i.op_register(1).is_xmm() => {
                let bytes = self.vector(r, &i, 1)?.to_le_bytes();
                let mask = (0..16).fold(0, |m, n| m | u64::from(bytes[n] >> 7) << n);
                Self::set(r, to, mask)?;
            }
            _ => return None,
        }
        r.rip = next;
        Some(())
    }

    /// Whether the code from `at` on is back at one of `body` within `steps`, whichever way its
    /// branches go.
    fn back_in(&mut self, at: u64, body: &std::collections::HashSet<u64>, steps: u32) -> bool {
        if body.contains(&at) {
            return true;
        }
        let Some(i) = self.at(at).filter(|_| steps > 0) else { return false };
        match i.flow_control() {
            FlowControl::Next => self.back_in(i.next_ip(), body, steps - 1),
            FlowControl::UnconditionalBranch => self.back_in(i.near_branch_target(), body, steps - 1),
            FlowControl::ConditionalBranch => {
                self.back_in(i.next_ip(), body, steps - 1) || self.back_in(i.near_branch_target(), body, steps - 1)
            }
            _ => false,
        }
    }
}

/// A loop shown to have no end: the places of its instructions.
#[derive(Debug)]
struct Endless {
    body: std::collections::HashSet<u64>,
    /// Its comparison of a group's sixteen tags with the one looked for.
    tags: u64,
}

/// The most instructions looked at: a table of 65,536 groups gone round twice.
const MOST_STEPS: u32 = 4_000_000;

/// Whether the code at `start` runs for ever over memory as it is: it comes back to a state it was
/// in, and a table's tags are compared on the way.
fn endless(m: &mut Machine, start: Regs) -> Option<Endless> {
    let mut r = start;
    // The comparison met first is where states are compared (Brent: the one kept is replaced after
    // 1, 2, 4... rounds, so what comes before the cycle does not matter).
    let mut tags = None;
    let (mut kept, mut rounds, mut keep_for) = (None, 0u64, 1u64);
    let mut body = std::collections::HashSet::new();
    for _ in 0..MOST_STEPS {
        let i = m.at(r.rip)?;
        if i.mnemonic() == Mnemonic::Vpcmpeqb && *tags.get_or_insert(r.rip) == r.rip {
            if kept == Some(r) {
                return Some(Endless { body, tags: r.rip });
            }
            rounds += 1;
            if rounds >= keep_for {
                (kept, rounds, keep_for) = (Some(r), 0, keep_for * 2);
                body.clear();
            }
        }
        body.insert(r.rip);
        m.step(&mut r)?;
    }
    None
}

/// How far from the loop its way back begins at most: past a slot that is not the one looked for
/// there is `blsr`, a branch, the step to the next group and the jump.
const BACK: u32 = 5;

/// The registers with which the thread at `start`, in the loop `e`, leaves it as after a find: at
/// the first group with an occupied slot that slot counts as the one asked for.
fn way_out(m: &mut Machine, start: Regs, e: &Endless) -> Option<Regs> {
    let mut r = start;
    // To a group with an occupied slot.
    let mut steps = 0;
    let slot = loop {
        let i = m.at(r.rip)?;
        if r.rip == e.tags {
            // (One side is the tag looked for in every byte, the other the group's own.)
            let (a, b) = (m.vector(&r, &i, 1)?, m.vector(&r, &i, 2)?);
            let same = |v: u128| v == u128::from_le_bytes([v as u8; 16]);
            let group = if i.op_kind(2) == OpKind::Memory || same(a) { b } else { a };
            if let Some(slot) = group.to_le_bytes().iter().position(|&t| t & 0x80 == 0) {
                break slot;
            }
        }
        m.step(&mut r)?;
        steps += 1;
        if steps > MOST_STEPS {
            return None;
        }
    };
    // That slot's tag is the one that matches.
    let to = m.at(r.rip)?.op0_register();
    m.step(&mut r)?;
    r.xmm[to.number()] = 0xFFu128 << (slot * 8);
    // On through the comparisons of the key, each taken as equal, until none sends it back.
    let (mut out, mut since, mut compared) = (None, 0, false);
    for _ in 0..200 {
        let i = m.at(r.rip)?;
        if compared && i.flow_control() == FlowControl::ConditionalBranch {
            let (on, away) = (i.next_ip(), i.near_branch_target());
            let taken = match (m.back_in(on, &e.body, BACK), m.back_in(away, &e.body, BACK)) {
                (true, false) => away,
                (false, true) => on,
                (true, true) => return None,
                (false, false) => return out,
            };
            // As after a comparison that was equal.
            (r.rip, r.zf, r.cf, r.sf, r.of) = (taken, true, false, false, false);
            (out, since) = (Some(r), 0);
            continue;
        }
        if i.rflags_modified() != 0 {
            compared = i.mnemonic() == Mnemonic::Cmp;
        }
        since += 1;
        if out.is_some() && since > 8 || m.step(&mut r).is_none() {
            return out;
        }
    }
    out
}

/// What [`free_probes`] found of one thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spin {
    /// Let out of a lookup without an end: it stood at the first, goes on at the second.
    Freed(u64, u64),
    /// In a lookup without an end that this knows no way out of.
    Endless(u64),
    /// Turns inside the title's code at this place; whether for ever is not known.
    Turns(u64),
}

/// What is to become of a thread with registers `r`.
fn judge(read: Read, r: Regs) -> (Spin, Option<Regs>) {
    let mut m = Machine::new(read);
    match endless(&mut m, r) {
        None => (Spin::Turns(r.rip), None),
        Some(e) => match way_out(&mut m, r, &e) {
            Some(out) => (Spin::Freed(r.rip, out.rip), Some(out)),
            None => (Spin::Endless(r.rip), None),
        },
    }
}

#[cfg(windows)]
mod threads {
    use super::{Regs, Spin, judge};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, M128A, ReadProcessMemory, SetThreadContext,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadTimes, OpenThread, ResumeThread, SuspendThread,
        THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
    };

    struct Thread(HANDLE);

    impl Drop for Thread {
        fn drop(&mut self) {
            // SAFETY: opened by `others`.
            unsafe { CloseHandle(self.0) };
        }
    }

    impl Thread {
        /// The processor time it has used, in 100 ns.
        fn used(&self) -> u64 {
            let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [a, b, kernel, user] = &mut t;
            // SAFETY: a live handle and four outputs.
            if unsafe { GetThreadTimes(self.0, a, b, kernel, user) } == 0 {
                return 0;
            }
            [t[2], t[3]].iter().map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)).sum()
        }
    }

    fn others() -> Vec<(u32, Thread)> {
        let mut found = Vec::new();
        // SAFETY: a snapshot of this process's threads, walked with a sized entry and closed; each
        // thread is opened for itself.
        unsafe {
            let (me, process) = (GetCurrentThreadId(), GetCurrentProcessId());
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return found;
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
                    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_SET_CONTEXT | THREAD_QUERY_INFORMATION;
                    let thread = OpenThread(access, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        found.push((entry.th32ThreadID, Thread(thread)));
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        found
    }

    fn read(at: u64, to: &mut [u8]) -> bool {
        let mut got = 0;
        // SAFETY: the kernel checks the address; the output is ours.
        let ok = unsafe {
            ReadProcessMemory(GetCurrentProcess(), at as *const _, to.as_mut_ptr().cast(), to.len(), &mut got)
        };
        ok != 0 && got == to.len()
    }

    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    fn regs(c: &CONTEXT) -> Regs {
        // SAFETY: with the floating point part asked for, the union holds the XMM registers.
        let xmm = unsafe { c.Anonymous.FltSave.XmmRegisters };
        Regs {
            gpr: [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15,
            ],
            xmm: xmm.map(|x| u128::from(x.High as u64) << 64 | u128::from(x.Low)),
            rip: c.Rip,
            ..Regs::default()
        }
        .with_flags(c.EFlags)
    }

    fn put(c: &mut CONTEXT, r: &Regs) {
        [
            c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15,
        ] = r.gpr;
        c.Anonymous.FltSave.XmmRegisters = r.xmm.map(|x| M128A { Low: x as u64, High: (x >> 64) as i64 });
        c.EFlags = r.flags(c.EFlags);
        c.Rip = r.rip;
    }

    pub(super) fn free_probes(title: &[std::ops::Range<usize>], free: bool) -> Vec<(u32, String, Spin)> {
        const LOOK: std::time::Duration = std::time::Duration::from_millis(60);
        let threads = others();
        let before: Vec<u64> = threads.iter().map(|(_, t)| t.used()).collect();
        let began = std::time::Instant::now();
        std::thread::sleep(LOOK);
        let passed = began.elapsed().as_nanos() as u64 / 100;
        let mut found = Vec::new();
        for ((id, t), before) in threads.iter().zip(before) {
            // One that waits uses no processor, and is not touched. (Times count in steps of 1/64
            // of a second.)
            if (t.used().saturating_sub(before)) * 2 < passed {
                continue;
            }
            // SAFETY: zeroed is a valid CONTEXT.
            let mut c = Aligned(unsafe { std::mem::zeroed() });
            c.0.ContextFlags = CONTEXT_FULL_AMD64;
            let mut spin = None;
            // SAFETY: suspends, reads, perhaps changes and resumes a thread that is not this one.
            // Nothing here waits for a lock it may hold: `judge` allocates, but only for a thread
            // that stands in the title's own code, in none of the heap's.
            unsafe {
                if SuspendThread(t.0) == u32::MAX {
                    continue;
                }
                if GetThreadContext(t.0, &mut c.0) != 0 && title.iter().any(|t| t.contains(&(c.0.Rip as usize))) {
                    let (is, out) = judge(&read, regs(&c.0));
                    spin = Some(is);
                    if let Some(out) = out {
                        put(&mut c.0, &out);
                        if !free || SetThreadContext(t.0, &c.0) == 0 {
                            spin = Some(Spin::Endless(out.rip));
                        }
                    }
                }
                ResumeThread(t.0);
            }
            if let Some(spin) = spin {
                found.push((*id, crate::stacks::name_of(t.0), spin));
            }
        }
        found
    }
}

/// Looks at every thread that uses a whole processor in the title's code (`title`, its image and what else counts as it) and,
/// with `free`, lets those out that turn in a table lookup without an end. Takes a sixteenth of a
/// second; for when no frame has begun for longer than a frame can take. Returns the thread's id
/// and name with what became of it.
#[cfg(windows)]
pub fn free_probes(title: &[std::ops::Range<usize>], free: bool) -> Vec<(u32, String, Spin)> {
    threads::free_probes(title, free)
}

/// The title's lookup of a tint, from its hash on (title+0x50EB7DD to the slot found), its
/// jumps short: `and eax, r10d; lea rbx, [rax+rax*8]; shl rbx, 4; vpcmpeqb xmm1, xmm0, [rdx+rbx];
/// vpmovmskb r11d, xmm1; test r11d, r11d; je next; add rbx, rdx; movzx r14d, r11w;
/// again: tzcnt r11d, r14d; cmp [rbx+r11*8+10h], ecx; jne other; movzx r13d, word [rbx+r11*8+14h]; ret;
/// other: blsr r14d, r14d; jne again; next: inc eax; jmp head`.
const LOOKUP: [u8; 72] = [
    0x44, 0x21, 0xD0, // and eax, r10d
    0x48, 0x8D, 0x1C, 0xC0, // lea rbx, [rax + rax*8]
    0x48, 0xC1, 0xE3, 0x04, // shl rbx, 4
    0xC5, 0xF9, 0x74, 0x0C, 0x1A, // vpcmpeqb xmm1, xmm0, [rdx + rbx]
    0xC5, 0x79, 0xD7, 0xD9, // vpmovmskb r11d, xmm1
    0x45, 0x85, 0xDB, // test r11d, r11d
    0x74, 0x2B, // je next (+0x44)
    0x48, 0x01, 0xD3, // add rbx, rdx
    0x45, 0x0F, 0xB7, 0xF3, // movzx r14d, r11w
    0xF3, 0x45, 0x0F, 0xBC, 0xDE, // again (+0x20): tzcnt r11d, r14d
    0x42, 0x39, 0x4C, 0xDB, 0x10, // cmp [rbx + r11*8 + 10h], ecx
    0x75, 0x0E, // jne other (+0x3A)
    0x46, 0x0F, 0xB7, 0x6C, 0xDB, 0x14, // movzx r13d, word [rbx + r11*8 + 14h]
    0x0F, 0x1F, 0x44, 0x00, 0x00, // nop
    0x90, 0x90, // nop, nop
    0xC3, // ret
    0xC4, 0xC2, 0x08, 0xF3, 0xCE, // other (+0x3A): blsr r14d, r14d
    0x75, 0xDF, // jne again
    0x90, 0x90, 0x90, // nops
    0xFF, 0xC0, // next (+0x44): inc eax
    0xEB, 0xB8, // jmp head
];

/// For tests: this thread looks for a key that is not in a table, with the title's own lookup in
/// memory of its own, whose place `code` is told first. Returns once something lets it out.
#[cfg(windows)]
pub fn test_lookup(code: impl FnOnce(std::ops::Range<usize>)) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    // SAFETY: fresh memory of ours, kept: the code in its first page, the table (one group, its
    // first slot of another key) in the second.
    let page = unsafe { VirtualAlloc(std::ptr::null(), 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }.cast::<u8>();
    if page.is_null() {
        return;
    }
    // `fn(key, table)`: rbx, r12 to r15 are the caller's; r10 is the table's mask, xmm0 the tag.
    let mut run = vec![
        0x53, 0x41, 0x55, 0x41, 0x56, // push rbx, r13, r14
        0x31, 0xC0, 0x45, 0x31, 0xD2, // xor eax, eax; xor r10d, r10d
        0xC5, 0xF1, 0xEF, 0xC9, // vpxor xmm1, xmm1, xmm1
        0xC5, 0xF9, 0xEF, 0xC0, // vpxor xmm0, xmm0, xmm0
        0xE8, 0x06, 0x00, 0x00, 0x00, // call the lookup
        0x41, 0x5E, 0x41, 0x5D, 0x5B, 0xC3, // pop r14, r13, rbx; ret
    ];
    run.extend(LOOKUP);
    // SAFETY: both within the memory above; the code ends in `ret` and keeps the caller's
    // registers. (The first slot's tag, 1, is not the 0 looked for; the others are free.)
    unsafe {
        std::ptr::copy_nonoverlapping(run.as_ptr(), page, run.len());
        page.add(0x1000).write_bytes(0x80, 16);
        page.add(0x1000).write(1);
        code(page as usize..page as usize + run.len());
        std::mem::transmute::<*mut u8, extern "system" fn(u64, *mut u8)>(page)(77, page.add(0x1000));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table of `groups` groups: sixteen tags and sixteen (key, value) pairs each.
    fn table(groups: usize, entries: &[(usize, usize, u8, u32, u16)]) -> Vec<u8> {
        let mut t = vec![0u8; groups * 144];
        for g in 0..groups {
            t[g * 144..g * 144 + 16].fill(0x80);
        }
        for &(g, s, tag, key, value) in entries {
            t[g * 144 + s] = tag;
            let at = g * 144 + 16 + s * 8;
            t[at..at + 4].copy_from_slice(&key.to_le_bytes());
            t[at + 4..at + 6].copy_from_slice(&value.to_le_bytes());
        }
        t
    }

    const CODE: u64 = 0x1000;
    const TABLE: u64 = 0x10_0000;

    fn memory(table: Vec<u8>) -> impl Fn(u64, &mut [u8]) -> bool {
        move |at, to| {
            let (from, base) = if at >= TABLE { (&table[..], TABLE) } else { (&LOOKUP[..], CODE) };
            let Some(start) = at.checked_sub(base).map(|n| n as usize).filter(|&n| n < from.len()) else { return false };
            to.fill(0xCC);
            let n = to.len().min(from.len() - start);
            to[..n].copy_from_slice(&from[start..start + n]);
            // (Code may be read past its end, a table not.)
            n == to.len() || base == CODE
        }
    }

    fn asks(key: u32, tag: u8, groups: u32) -> Regs {
        let mut r = Regs { rip: CODE, ..Regs::default() };
        (r.gpr[0], r.gpr[1], r.gpr[2], r.gpr[10]) = (3, u64::from(key), TABLE, u64::from(groups - 1));
        r.xmm[0] = u128::from_le_bytes([tag; 16]);
        r
    }

    #[test]
    fn a_key_that_is_there_is_no_endless_loop() {
        let read = memory(table(8, &[(5, 2, 0x11, 77, 9)]));
        assert!(matches!(judge(&read, asks(77, 0x11, 8)), (Spin::Turns(_), None)));
    }

    #[test]
    fn a_key_that_is_not_there_is_left_as_after_a_find() {
        for (tag, why) in [(0x22, "no tag like it"), (0x11, "another key's tag")] {
            let read = memory(table(8, &[(1, 4, 0x11, 55, 1234)]));
            let mut start = asks(77, tag, 8);
            // From anywhere in the loop.
            for skip in 0..30 {
                let (spin, out) = judge(&read, start);
                let out = out.unwrap_or_else(|| panic!("{why}, {skip} in: {spin:?}"));
                assert_eq!(spin, Spin::Freed(start.rip, CODE + 0x2C), "{why}, {skip} in");
                let mut m = Machine::new(&read);
                let mut r = out;
                m.step(&mut r).expect("the value is read");
                assert_eq!(r.gpr[13], 1234, "the one entry's value");
                m.step(&mut start).expect("the loop goes on");
            }
        }
    }

    /// A thread that looks for ever for what is not there goes on; without this it never would.
    #[cfg(windows)]
    #[test]
    fn a_thread_in_an_endless_lookup_is_let_out() {
        let (tell, code) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || test_lookup(|c| tell.send(c).expect("the test waits")));
        let code = code.recv().expect("begun");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!thread.is_finished(), "it has no end of its own");
        for _ in 0..100 {
            if free_probes(std::slice::from_ref(&code), true).iter().any(|f| matches!(f.2, Spin::Freed(..))) {
                break;
            }
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !thread.is_finished() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(thread.is_finished(), "let out");
    }

    #[test]
    fn an_empty_table_has_no_way_out() {
        let read = memory(table(4, &[]));
        assert!(matches!(judge(&read, asks(1, 1, 4)), (Spin::Endless(_), None)));
    }

    /// Every such loop of a title image (`LARP_TEST_TITLE`, with the offsets of their tag
    /// comparisons, one hexadecimal number a line, in `LARP_TEST_PROBES`), over tables with one
    /// entry that is not the one asked for: how many are known as endless, and left.
    #[test]
    #[ignore = "needs the title's image"]
    fn the_titles_own_loops_are_left() {
        let path = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
        let image = std::fs::read(path("LARP_TEST_TITLE")).expect("the image");
        let base = 0x1_4000_0000u64;
        // (Its sections, by the headers: offset in memory, in the file, and size.)
        let word = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap()) as usize;
        let pe = word(0x3C);
        let (count, optional) = (word(pe + 6) & 0xFFFF, word(pe + 20) & 0xFFFF);
        let sections: Vec<[usize; 3]> =
            (0..count).map(|n| pe + 24 + optional + n * 40).map(|h| [word(h + 12), word(h + 20), word(h + 16)]).collect();
        let read = |at: u64, to: &mut [u8]| {
            let rva = at.wrapping_sub(base) as usize;
            if to.len() == 16 {
                to.fill(0x80);
                to[3] = 1;
            } else if let Some(s) = sections.iter().find(|s| to.len() == 15 && (s[0]..s[0] + s[2]).contains(&rva)) {
                let from = s[1] + rva - s[0];
                to.copy_from_slice(&image[from..from + 15]);
            } else {
                to.fill(0);
            }
            true
        };
        let mut count = std::collections::BTreeMap::new();
        for line in std::fs::read_to_string(path("LARP_TEST_PROBES")).expect("the offsets").lines() {
            let rip = base + u64::from_str_radix(line.trim(), 16).expect("a number");
            let r = Regs { gpr: [7; 16], xmm: [u128::from_le_bytes([0x7E; 16]); 16], rip, ..Regs::default() };
            let kind = match judge(&read, r).0 {
                Spin::Freed(..) => "left",
                Spin::Endless(_) => "endless, no way out",
                Spin::Turns(_) => "not known as endless",
            };
            let list: &mut Vec<String> = count.entry(kind).or_default();
            list.push(line.to_owned());
        }
        for (kind, list) in &count {
            println!("{kind}: {} {:?}", list.len(), &list[..list.len().min(12)]);
        }
    }
}
