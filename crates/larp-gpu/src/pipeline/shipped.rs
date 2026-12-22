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
fn parse(text: &str) -> Shipped {
    let mut list = Shipped::default();
    for line in text.lines() {
        let Some((kind, key)) = line.trim().split_once(' ') else { continue };
        if kind == "t" {
            list.ms.extend(super::took::line(key).map(|(key, ms)| (key.to_owned(), ms)));
            continue;
        }
        if !super::took::is_key(key) {
            continue;
        }
        match kind {
            "g" => list.drawn.insert(key.to_owned()),
            "c" => list.dispatched.insert(key.to_owned()),
            "q" => list.quads.insert(key.to_owned()),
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
        let text = format!("# g {}\n\ng {}\r\nc {}\nq {}\nx {}\ng 12\ng {}\nt {} 1500\nt {}\nt {} x\n", key('a'), key('a'), key('b'), key('c'), key('d'), key('Z'), key('b'), key('a'), key('c'));
        let list = parse(&text);
        assert_eq!(list.drawn, HashSet::from([key('a')]));
        assert_eq!(list.dispatched, HashSet::from([key('b')]));
        assert_eq!(list.quads, HashSet::from([key('c')]));
        assert_eq!(list.ms, HashMap::from([(key('b'), 1500)]));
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
        assert_eq!(list.drawn.len() + list.dispatched.len() + list.quads.len() + list.ms.len(), lines);
        assert!(!list.ms.is_empty() && list.ms.keys().all(|k| list.drawn.contains(k) || list.dispatched.contains(k)));
        assert!(list.drawn.len() >= 200 && !list.dispatched.is_empty());
    }
}
