//! The order of a drain's copies between textures, with the moves between states they need in as few
//! barrier calls as that order allows (`Host::mips_send`).
//!
//! Each copy needs its textures in a state. A texture that is in another is moved first, and moves
//! of textures no copy in between uses can go in one call. So the copies are cut into groups: a
//! group ends where a copy needs a texture in another state than a copy of the group used it in.
//! All moves of a group go ahead of it in one call. The copies stay in their order, and each
//! texture goes through the same states with the same copies between them as with a call for each
//! copy. (Grouping such moves is an idea of the larp project's, its change 4404.)

use std::ops::Range;

/// A copy, its textures by index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    /// From upload memory into a texture.
    Upload(usize),
    /// From a texture into another.
    Copy { from: usize, into: usize },
}

/// What an entry of a drain does, its textures not looked up yet.
pub(crate) enum Asked<'a, T> {
    Upload(&'a T),
    Copy { from: &'a T, into: &'a T },
    /// No copy: the texture is only the drain's.
    Shown(&'a T),
}

/// The copies of a drain's entries, one place for each entry: `None` where it copies nothing, or
/// where the host has no texture for one it names (`find`, which is asked for every texture named,
/// in order).
pub(crate) fn steps<'a, T: 'a>(asked: impl Iterator<Item = Asked<'a, T>>, mut find: impl FnMut(&'a T) -> Option<usize>) -> Vec<Option<Step>> {
    asked
        .map(|a| match a {
            Asked::Upload(into) => find(into).map(Step::Upload),
            Asked::Copy { from, into } => {
                let (from, into) = (find(from), find(into));
                Some(Step::Copy { from: from?, into: into? })
            }
            Asked::Shown(texture) => {
                find(texture);
                None
            }
        })
        .collect()
}

/// A texture's move: its index, the state it is in, the state it goes to.
pub(crate) type Move<S> = (usize, S, S);

/// Hands `group` each group of `steps`: its moves, for one barrier call, and the steps to copy after
/// it. `states` are the textures' states, on return those after the last step; `source` and
/// `destination` the states a copy reads and writes in.
pub(crate) fn groups<S: Copy + PartialEq>(
    states: &mut [S],
    steps: &[Option<Step>],
    source: S,
    destination: S,
    mut group: impl FnMut(&[Move<S>], Range<usize>),
) {
    // The last group that used each texture, counted from 1.
    let mut used = vec![0usize; states.len()];
    let mut now = 1;
    let mut moves: Vec<Move<S>> = Vec::new();
    let mut start = 0;
    for (at, step) in steps.iter().enumerate() {
        let needs = match *step {
            None => continue,
            Some(Step::Upload(into)) => [Some((into, destination)), None],
            Some(Step::Copy { from, into }) => [Some((from, source)), Some((into, destination))],
        };
        if needs.iter().flatten().any(|&(i, state)| used[i] == now && states[i] != state) {
            group(&moves, start..at);
            moves.clear();
            start = at;
            now += 1;
        }
        for (i, state) in needs.into_iter().flatten() {
            if states[i] != state {
                moves.push((i, states[i], state));
                states[i] = state;
            }
            used[i] = now;
        }
    }
    if start < steps.len() {
        group(&moves, start..steps.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum State {
        Rest,
        /// Rests readable by copies too, as a loaded texture does.
        RestSource,
        Source,
        Destination,
    }
    use State::*;

    /// What a list is told, in order.
    #[derive(Clone, PartialEq, Eq, Debug)]
    enum Said {
        Barriers(Vec<Move<State>>),
        /// The entry copied and its textures.
        Copied(usize, Step),
    }

    /// An entry of a drain, its textures by name.
    #[derive(Clone, Copy, Debug)]
    enum Op {
        Upload(usize),
        Copy(usize, usize),
        Shows(usize),
    }

    /// A texture: the state the drain finds it in, the one it rests in, and whether the host has it.
    type Texture = (State, State, bool);

    /// The drain's textures as they are met: their names and states.
    struct Seen<'a> {
        textures: &'a [Texture],
        names: Vec<usize>,
        states: Vec<State>,
    }

    impl Seen<'_> {
        fn find(&mut self, name: usize) -> Option<usize> {
            if let Some(i) = self.names.iter().position(|&n| n == name) {
                return Some(i);
            }
            let (state, _, there) = self.textures[name];
            there.then(|| {
                self.names.push(name);
                self.states.push(state);
                self.names.len() - 1
            })
        }
        fn rest(&mut self, said: &mut Vec<Said>) {
            let mut moves = Vec::new();
            for i in 0..self.names.len() {
                let rest = self.textures[self.names[i]].1;
                if self.states[i] != rest {
                    moves.push((i, self.states[i], rest));
                    self.states[i] = rest;
                }
            }
            if !moves.is_empty() {
                said.push(Said::Barriers(moves));
            }
        }
    }

    /// The list as it was written before: a barrier call ahead of each copy that needs one.
    fn one_by_one(textures: &[Texture], ops: &[Op]) -> (Vec<Said>, Vec<usize>) {
        let mut seen = Seen { textures, names: Vec::new(), states: Vec::new() };
        let mut said = Vec::new();
        for (at, op) in ops.iter().enumerate() {
            let (needs, step) = match *op {
                Op::Shows(t) => {
                    seen.find(t);
                    continue;
                }
                Op::Upload(t) => {
                    let Some(i) = seen.find(t) else { continue };
                    (vec![(i, Destination)], Step::Upload(i))
                }
                Op::Copy(from, into) => {
                    let (Some(from), Some(into)) = (seen.find(from), seen.find(into)) else { continue };
                    (vec![(from, Source), (into, Destination)], Step::Copy { from, into })
                }
            };
            let mut moves = Vec::new();
            for (i, state) in needs {
                if seen.states[i] != state {
                    moves.push((i, seen.states[i], state));
                    seen.states[i] = state;
                }
            }
            if !moves.is_empty() {
                said.push(Said::Barriers(moves));
            }
            said.push(Said::Copied(at, step));
        }
        seen.rest(&mut said);
        (said, seen.names)
    }

    fn grouped(textures: &[Texture], ops: &[Op]) -> (Vec<Said>, Vec<usize>) {
        let mut seen = Seen { textures, names: Vec::new(), states: Vec::new() };
        let asked = ops.iter().map(|op| match op {
            Op::Upload(t) => Asked::Upload(t),
            Op::Copy(from, into) => Asked::Copy { from, into },
            Op::Shows(t) => Asked::Shown(t),
        });
        let steps = steps(asked, |&t| seen.find(t));
        let mut said = Vec::new();
        groups(&mut seen.states, &steps, Source, Destination, |moves, range| {
            if !moves.is_empty() {
                said.push(Said::Barriers(moves.to_vec()));
            }
            said.extend(range.filter_map(|at| Some(Said::Copied(at, steps[at]?))));
        });
        seen.rest(&mut said);
        (said, seen.names)
    }

    /// What the list says of texture `i`: its moves and the copies that name it, in order.
    fn of(said: &[Said], i: usize) -> Vec<Said> {
        said.iter()
            .flat_map(|s| match s {
                Said::Barriers(moves) => moves.iter().filter(|m| m.0 == i).map(|&m| Said::Barriers(vec![m])).collect(),
                Said::Copied(_, Step::Upload(into)) if *into == i => vec![s.clone()],
                Said::Copied(_, Step::Copy { from, into }) if *from == i || *into == i => vec![s.clone()],
                Said::Copied(..) => Vec::new(),
            })
            .collect()
    }

    fn calls(said: &[Said]) -> usize {
        said.iter().filter(|s| matches!(s, Said::Barriers(_))).count()
    }

    /// Both lists make the same copies in the same order, and each texture has the same moves with the
    /// same copies between them; the barrier calls of each.
    fn same(textures: &[Texture], ops: &[Op]) -> (usize, usize) {
        let (old, old_names) = one_by_one(textures, ops);
        let (new, names) = grouped(textures, ops);
        assert_eq!(names, old_names, "{ops:?}");
        let copies = |said: &[Said]| said.iter().filter(|s| matches!(s, Said::Copied(..))).cloned().collect::<Vec<_>>();
        assert_eq!(copies(&new), copies(&old), "{ops:?}");
        for i in 0..names.len() {
            assert_eq!(of(&new, i), of(&old, i), "texture {i} of {ops:?}");
        }
        assert!(calls(&new) <= calls(&old), "{ops:?}");
        (calls(&old), calls(&new))
    }

    const NEW: Texture = (Destination, Rest, true);
    const RESIDENT: Texture = (Rest, Rest, true);
    const LOADED: Texture = (RestSource, RestSource, true);
    const REFUSED: Texture = (Destination, Rest, false);

    #[test]
    fn textures_that_grow_or_shrink_are_moved_in_one_call() {
        // Two that grow (levels uploaded, the kept ones copied from the older texture), one that
        // shrinks (all its levels copied), one new, a loaded one.
        let textures = [RESIDENT, NEW, RESIDENT, NEW, RESIDENT, NEW, NEW, LOADED, NEW];
        let ops = [
            Op::Upload(1),
            Op::Copy(0, 1),
            Op::Shows(1),
            Op::Upload(3),
            Op::Copy(2, 3),
            Op::Shows(3),
            Op::Copy(4, 5),
            Op::Shows(5),
            Op::Upload(6),
            Op::Shows(6),
            Op::Copy(7, 8),
            Op::Shows(8),
        ];
        assert_eq!(same(&textures, &ops), (5, 2));
    }

    #[test]
    fn a_texture_replaced_twice_in_a_drain_is_filled_before_it_is_read() {
        let textures = [RESIDENT, NEW, NEW, RESIDENT, NEW];
        let ops = [Op::Upload(1), Op::Copy(0, 1), Op::Shows(1), Op::Upload(2), Op::Copy(1, 2), Op::Shows(2), Op::Copy(3, 4), Op::Shows(4)];
        assert_eq!(same(&textures, &ops), (4, 3));
        // Read, then filled again.
        assert_eq!(same(&[RESIDENT, NEW], &[Op::Copy(0, 1), Op::Upload(0), Op::Upload(0)]), (3, 3));
    }

    #[test]
    fn one_the_host_refused_has_no_copy_and_no_state() {
        let textures = [RESIDENT, REFUSED, NEW, REFUSED];
        let ops = [Op::Upload(1), Op::Copy(0, 1), Op::Shows(1), Op::Copy(3, 2), Op::Shows(2), Op::Upload(2)];
        same(&textures, &ops);
        let (said, _) = grouped(&textures, &ops);
        assert_eq!(said, [Said::Copied(5, Step::Upload(1)), Said::Barriers(vec![(1, Destination, Rest)])]);
    }

    #[test]
    fn a_drain_that_copies_nothing_moves_only_what_does_not_rest() {
        same(&[RESIDENT, NEW], &[Op::Shows(0), Op::Shows(1)]);
        assert!(grouped(&[RESIDENT], &[Op::Shows(0)]).0.is_empty());
        assert!(grouped(&[], &[]).0.is_empty());
    }

    #[test]
    fn mixed_drains_say_the_same_of_every_texture() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (mut before, mut after) = (0, 0);
        for _ in 0..5_000 {
            let count = 2 + next(12);
            let textures: Vec<Texture> = (0..count).map(|_| [NEW, NEW, RESIDENT, RESIDENT, LOADED, REFUSED][next(6)]).collect();
            let ops: Vec<Op> = (0..next(30))
                .map(|_| {
                    let (a, b) = (next(count), next(count - 1));
                    match next(4) {
                        0 | 1 => Op::Copy(a, if b >= a { b + 1 } else { b }),
                        2 => Op::Upload(a),
                        _ => Op::Shows(a),
                    }
                })
                .collect();
            let (old, new) = same(&textures, &ops);
            before += old;
            after += new;
        }
        assert!(after < before, "{after} of {before}");
    }
}
