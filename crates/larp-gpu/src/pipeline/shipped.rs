//! The pipelines play asks for on any PC, shipped with the layer
//! (`larp_game::hot_pipelines`): read beside what this PC's own runs
//! listed (`super::created`), so that a first run has a list too. Without
//! one a `drawn` hold stands as `all` (`make::hold_drawn`), and the title
//! is held for all it creates, some 60,000 pipelines before its menu
//! takes input and 23,500 at its first load.
//!
//! Only the reading joins them: the files under the cache keep what this
//! PC's draws asked for and nothing else.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// The shipped keys by kind.
#[derive(Default, Debug)]
pub(super) struct Shipped {
    pub(super) drawn: HashSet<String>,
    pub(super) dispatched: HashSet<String>,
    pub(super) quads: HashSet<String>,
    /// The title is held for them too, up to a limit, but they are let go once made: one for each
    /// program that players' draws waited for, and for the passes of the materials listed; with
    /// their place in the list from 0 on.
    pub(super) base: HashMap<String, u32>,
    /// The pipelines the title makes others of only when it first draws them, and what those
    /// change of its state (`super::make`'s `late_forms`).
    pub(super) late: HashMap<String, Vec<Vec<(u8, u32)>>>,
    /// What is made ahead of the rest, with their place in the list from 0 on.
    pub(super) next: HashMap<String, u32>,
    /// The driver's milliseconds for some of them (`super::took`).
    pub(super) ms: HashMap<String, u32>,
}

static TEXT: OnceLock<&'static str> = OnceLock::new();

pub(super) fn use_list(text: &'static str) {
    let _ = TEXT.set(text);
}

/// The shipped list; empty where the build of the title has none ([`use_list`]).
pub(super) fn list() -> &'static Shipped {
    static LIST: OnceLock<Shipped> = OnceLock::new();
    LIST.get_or_init(|| {
        let list = of(TEXT.get().copied());
        tracing::info!(
            drawn = list.drawn.len(),
            dispatched = list.dispatched.len(),
            quads = list.quads.len(),
            base = list.base.len(),
            likely = list.next.len(),
            times = list.ms.len(),
            "pipelines: the list shipped with the build is read beside this PC's own"
        );
        list
    })
}

/// The list of `text`, with nothing asked for it; none: empty.
fn of(text: Option<&str>) -> Shipped {
    parse(text.unwrap_or_default())
}

/// Reads `<kind> <key>` lines, and `t <key> <ms>` ones; comments and lines of another form are left out.
pub(super) fn parse(text: &str) -> Shipped {
    let mut list = Shipped::default();
    for line in text.lines() {
        let Some((kind, key)) = line.trim().split_once(' ') else { continue };
        if kind == "t" {
            list.ms.extend(super::took::line(key).map(|(key, ms)| (key.to_owned(), ms)));
            continue;
        }
        if kind == "l" {
            let Some((key, changes)) = key.split_once(' ') else { continue };
            let change = |c: &str| c.split_once('=').and_then(|(at, to)| Some((at.parse().ok()?, to.parse().ok()?)));
            if let Some(changes) = changes.split(',').map(change).collect::<Option<Vec<_>>>().filter(|_| super::took::is_key(key)) {
                list.late.entry(key.to_owned()).or_default().push(changes);
            }
            continue;
        }
        if !super::took::is_key(key) {
            continue;
        }
        match kind {
            "g" => list.drawn.insert(key.to_owned()),
            "c" => list.dispatched.insert(key.to_owned()),
            "q" => list.quads.insert(key.to_owned()),
            "b" => {
                let place = list.base.len() as u32;
                list.base.insert(key.to_owned(), place).is_none()
            }
            "n" => {
                let place = list.next.len() as u32;
                list.next.insert(key.to_owned(), place).is_none()
            }
            _ => continue,
        };
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_told_apart_and_other_lines_left_out() {
        let key = |c: char| c.to_string().repeat(32);
        let text = format!("# g {}\n\ng {}\r\nc {}\nq {}\nx {}\ng 12\ng {}\nt {} 1500\nt {}\nt {} x\nn {}\nn {}\nb {}\nl {} 3=5,90=1\nl {} 4=0\nl {} 4=\n", key('a'), key('a'), key('b'), key('c'), key('d'), key('Z'), key('b'), key('a'), key('c'), key('f'), key('e'), key('d'), key('e'), key('e'), key('f'));
        let list = parse(&text);
        assert_eq!(list.drawn, HashSet::from([key('a')]));
        assert_eq!(list.dispatched, HashSet::from([key('b')]));
        assert_eq!(list.quads, HashSet::from([key('c')]));
        assert_eq!(list.late, HashMap::from([(key('e'), vec![vec![(3, 5), (90, 1)], vec![(4, 0)]])]));
        assert_eq!(list.base, HashMap::from([(key('d'), 0)]));
        assert_eq!(list.ms, HashMap::from([(key('b'), 1500)]));
        assert_eq!(list.next, HashMap::from([(key('f'), 0), (key('e'), 1)]));
    }

    /// The list is read with nothing set for it; a build of the title without one adds nothing
    /// to this PC's own lists.
    #[test]
    fn the_list_is_read_by_default_and_a_build_without_one_adds_nothing() {
        let list = of(Some(include_str!("../../../larp-game/src/hot_pipelines/b99f876b74d4a77f.txt")));
        assert!(!list.drawn.is_empty() && !list.dispatched.is_empty() && !list.quads.is_empty());
        let none = of(None);
        assert!(none.drawn.is_empty() && none.dispatched.is_empty() && none.quads.is_empty());
    }

    /// The list in the tree reads whole, and is long enough for a `drawn` hold.
    #[test]
    fn the_shipped_list_reads_whole() {
        let text = include_str!("../../../larp-game/src/hot_pipelines/b99f876b74d4a77f.txt");
        let list = parse(text);
        let lines = text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).count();
        let of = [list.drawn.len(), list.dispatched.len(), list.quads.len(), list.base.len(), list.ms.len(), list.next.len(), list.late.values().map(Vec::len).sum()];
        assert_eq!(of.iter().sum::<usize>(), lines);
        let held = |k: &String| list.drawn.contains(k) || list.quads.contains(k) || list.dispatched.contains(k);
        assert!(!list.base.keys().any(held));
        assert!(!list.next.keys().any(|k| held(k) || list.base.contains_key(k)));
        assert!(!list.ms.is_empty() && list.ms.keys().all(|k| list.drawn.contains(k) || list.dispatched.contains(k)));
        assert!(list.drawn.len() >= 200 && !list.dispatched.is_empty());
    }
}
