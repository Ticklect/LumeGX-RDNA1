//! What a drain takes of the handles' ops ([`take`]), and what it leaves for
//! a later one: the ops of a texture the host had no memory for. Sent
//! without it, its copies were lost and the handle showed nothing, or, made
//! at a later try, whatever its memory held.
//!
//! An op waits if it names such a texture, or one an op that waits names: a
//! copy out of the refused one, a later write of the copy's destination. The
//! rest goes, so that one refused texture holds up no other's streaming. A
//! handle shows the last texture ready for it: one shown while an earlier
//! one of the handle waits takes that one's place for good.
//!
//! The ops that wait keep their upload memory, just when memory is short:
//! past [`most`] the oldest go without their texture, which is given up
//! (`Hosted::give_up`): the handle then shows nothing until its next change.

use std::collections::{HashMap, HashSet};

use super::*;

static HELD: Mutex<Vec<Op>> = Mutex::new(Vec::new());

/// Upload memory the ops that wait may keep: a small part of it while the
/// PC is short of memory.
fn most() -> u64 {
    if crate::commitmem::tight() { 32 << 20 } else { 128 << 20 }
}

/// What an op names, each texture by its address.
#[derive(Clone, Copy)]
enum Names {
    Write(usize),
    Copy { from: usize, into: usize },
    Shows { handle: u64, texture: usize },
}

fn names(op: &Op) -> Names {
    let of = |h: &Arc<Hosted>| Arc::as_ptr(h) as usize;
    match op {
        Op::Upload { into, .. } => Names::Write(of(into)),
        Op::Copy { from, into, .. } => Names::Copy { from: of(from), into: of(into) },
        Op::Shows { handle, hosted } => Names::Shows { handle: *handle, texture: of(hosted) },
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fate {
    Goes,
    Waits,
    /// Not needed any more: another texture is shown at the handle.
    Over,
}

/// What becomes of each of `ops`, in their order; `lacks`: whether a texture
/// could not be made and may be later.
fn fates(ops: &[Names], lacks: impl Fn(usize) -> bool) -> Vec<Fate> {
    let mut waiting: HashSet<usize> = HashSet::new();
    let mut shows: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut fates = vec![Fate::Goes; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let waits = |t: usize| waiting.contains(&t) || lacks(t);
        match *op {
            Names::Write(into) if waits(into) => {
                waiting.insert(into);
                fates[i] = Fate::Waits;
            }
            Names::Copy { from, into } if waits(from) || waits(into) => {
                waiting.extend([from, into]);
                fates[i] = Fate::Waits;
            }
            Names::Shows { handle, texture } if waits(texture) => {
                shows.entry(handle).or_default().push(i);
                fates[i] = Fate::Waits;
            }
            Names::Shows { handle, .. } => {
                for before in shows.remove(&handle).unwrap_or_default() {
                    fates[before] = Fate::Over;
                }
            }
            _ => {}
        }
    }
    fates
}

/// How many of the oldest ops go so that the buffers of the rest hold `most`
/// bytes: `ops` has each op's buffer and that buffer's whole size (a small
/// upload keeps all of the arena it was cut from).
fn over(ops: &[Option<(usize, u64)>], most: u64) -> usize {
    let mut users: HashMap<usize, usize> = HashMap::new();
    let mut held = 0;
    for &(buffer, bytes) in ops.iter().flatten() {
        let n = users.entry(buffer).or_default();
        if *n == 0 {
            held += bytes;
        }
        *n += 1;
    }
    let mut go = 0;
    while held > most && go < ops.len() {
        if let Some((buffer, bytes)) = ops[go]
            && let Some(n) = users.get_mut(&buffer)
        {
            *n -= 1;
            if *n == 0 {
                held -= bytes;
            }
        }
        go += 1;
    }
    go
}

/// The upload buffer an op keeps, and its size.
fn buffer(op: &Op) -> Option<(usize, u64)> {
    let Op::Upload { buffer, .. } = op else { return None };
    // SAFETY: a plain query on a live resource.
    Some((windows::core::Interface::as_raw(buffer) as usize, unsafe { buffer.GetDesc() }.Width))
}

/// The textures `op` names.
fn textures(op: &Op) -> impl Iterator<Item = &Arc<Hosted>> {
    let (one, other) = match op {
        Op::Upload { into, .. } => (into, None),
        Op::Copy { from, into, .. } => (from, Some(into)),
        Op::Shows { hosted, .. } => (hosted, None),
    };
    std::iter::once(one).chain(other)
}

/// What waits for the submission about to start, in order: what waited at
/// the drains before, then what was queued since, without what goes on
/// waiting for its texture.
pub(crate) fn take() -> Vec<Op> {
    let mut ops = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
    ops.append(&mut OPS.lock().unwrap_or_else(|e| e.into_inner()));
    // (Each texture is made here if none needed it yet: a drain that finds
    // it refused has the copies no more.)
    let mut lacking: HashSet<usize> = HashSet::new();
    for hosted in ops.iter().flat_map(textures) {
        if hosted.made().is_some() || hosted.unmade() {
            continue;
        }
        let made = {
            let _timed = crate::stutter::time(crate::stutter::Work::Making);
            hosted.texture(crate::texevents::Maker::Drain).is_some()
        };
        if !made && !hosted.unmade() {
            lacking.insert(Arc::as_ptr(hosted) as usize);
        }
    }
    if lacking.is_empty() {
        return ops;
    }
    let split = |ops: Vec<Op>, lacking: &HashSet<usize>| {
        let named: Vec<Names> = ops.iter().map(names).collect();
        let (mut go, mut wait) = (Vec::new(), Vec::new());
        for (op, fate) in ops.into_iter().zip(fates(&named, |t| lacking.contains(&t))) {
            match fate {
                Fate::Goes => go.push(op),
                Fate::Waits => wait.push(op),
                Fate::Over => {}
            }
        }
        (go, wait)
    };
    let (mut go, mut wait) = split(ops, &lacking);
    let kept: Vec<Option<(usize, u64)>> = wait.iter().map(buffer).collect();
    let n = over(&kept, most());
    if n > 0 {
        // The textures the oldest wait for are given up, and what waited for
        // no other goes, still in order.
        let mut given_up = 0;
        for hosted in wait[..n].iter().flat_map(textures) {
            if lacking.remove(&(Arc::as_ptr(hosted) as usize)) {
                hosted.give_up();
                given_up += 1;
            }
        }
        let (more, rest) = split(std::mem::take(&mut wait), &lacking);
        go.extend(more);
        wait = rest;
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                textures = given_up,
                "mips: textures the host has no memory for are given up: their waiting uploads keep too much memory (said once)"
            );
        });
    }
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = wait;
    go
}

#[cfg(test)]
mod tests {
    use super::*;
    use Fate::{Goes, Over, Waits};

    const MB: u64 = 1 << 20;

    #[test]
    fn only_what_depends_on_a_refused_texture_waits() {
        let ops = [
            Names::Write(1),
            Names::Write(9),
            // 1 is refused: the copy out of it, what shows the copy, a later
            // write of the copy's destination and a copy further on wait.
            Names::Copy { from: 1, into: 2 },
            Names::Shows { handle: 20, texture: 2 },
            Names::Write(2),
            Names::Copy { from: 2, into: 3 },
            Names::Shows { handle: 30, texture: 3 },
            Names::Shows { handle: 90, texture: 9 },
            Names::Copy { from: 9, into: 8 },
        ];
        assert_eq!(fates(&ops, |t| t == 1), [Waits, Goes, Waits, Waits, Waits, Waits, Waits, Goes, Goes]);
        assert!(fates(&ops, |_| false).iter().all(|f| *f == Goes));
    }

    #[test]
    fn a_source_is_not_written_before_the_copy_that_waits() {
        // 5 is made; its copy into the refused 6 waits, so the next write of
        // 5 does.
        let ops = [Names::Copy { from: 5, into: 6 }, Names::Write(5)];
        assert_eq!(fates(&ops, |t| t == 6), [Waits, Waits]);
    }

    #[test]
    fn an_older_texture_is_never_shown_after_a_newer_one() {
        let ops = [
            Names::Write(1),
            Names::Shows { handle: 7, texture: 1 },
            Names::Shows { handle: 8, texture: 1 },
            Names::Write(2),
            Names::Shows { handle: 7, texture: 2 },
        ];
        assert_eq!(fates(&ops, |t| t == 1), [Waits, Over, Waits, Goes, Goes]);
        // Both refused: both wait, in their order.
        assert_eq!(fates(&ops, |_| true), [Waits; 5]);
    }

    #[test]
    fn the_oldest_go_until_the_rest_keep_no_more_than_the_bound() {
        // Four uploads cut from one arena keep it whole until the last goes.
        let arena = Some((1, 32 * MB));
        let ops = [arena, None, arena, arena, arena, None, Some((2, 8 * MB))];
        assert_eq!(over(&ops, 40 * MB), 0);
        assert_eq!(over(&ops, 39 * MB), 5);
        assert_eq!(over(&ops, 7 * MB), 7);
        assert_eq!(over(&[], 0), 0);
    }

    #[test]
    fn the_bound_holds_through_a_long_refusal() {
        // A buffer of 8 MB every drain, none of whose textures can be made.
        let mut held: Vec<Option<(usize, u64)>> = Vec::new();
        for k in 0..1000 {
            held.push(Some((k, 8 * MB)));
            held.drain(..over(&held, 32 * MB));
            assert!(held.len() <= 4);
        }
        assert_eq!(held[0], Some((996, 8 * MB)), "the newest stay");
    }
}
