//! Transient tables consume the view's published word directly. The immutable
//! scratch copy is still list-owned. A word carries no permission to omit
//! a resource dependency. Only Seen can discharge that duty for this list.

use super::{Entry, HostList, Lasts, Own, ResourceType, State, readable};
use crate::descriptor::stage;
use std::cell::Cell;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(feature = "diagnostics")
            && crate::perf_flags::speed_on("LARP_TABLE_PUBLISHED");
        if on {
            tracing::info!("transient tables: consume published slots (LARP_TABLE_PUBLISHED)");
        }
        on
    })
}

// An absent backing is a miss. A backing whose access cannot be remembered
// has already been processed for this bind and stays owed for the next.
fn materialize(
    word: u32,
    read: bool,
    ready: Option<Lasts>,
    access: impl FnOnce() -> Option<Option<Lasts>>,
) -> Option<Entry> {
    let ready = if read && ready.is_none() {
        access()?
    } else {
        ready
    };
    Some(Entry {
        word,
        owed: ready.is_none(),
        lasts: ready.unwrap_or(Lasts::Counts),
        own: Own::None,
        shared: true,
    })
}

impl State {
    pub(super) fn published_entry(
        &mut self,
        list: &HostList,
        record: Option<&[u64; 4]>,
        kind: ResourceType,
        read: bool,
        frame: u64,
    ) -> Option<Entry> {
        if !matches!(kind, ResourceType::Srv | ResourceType::Uav) {
            return None;
        }
        let record = crate::descriptor::staged_of(record?)?;
        let slot = stage::published(&record, &self.live, frame)?;
        let n = stage::numbered(slot.index)?;
        let seen = &mut self.seen;
        let ready = seen.ready(list, n, kind, slot.texture);
        let entry = materialize(slot.index, read, ready, || {
            let taken = slot.backing()?;
            if let Some(steady) = readable(list, kind, taken.view(), Some(&taken)) {
                seen.made_ready(list, n, steady);
            }
            Some(seen.ready(list, n, kind, slot.texture))
        })?;
        seen.named.set(n);
        Some(entry)
    }
}

// Aggregate on each recording thread. One shared update per 256 tables.
#[derive(Default, Clone, Copy)]
pub(super) struct Coverage {
    pub(super) published: u64,
    pub(super) resolved: u64,
}
static TOTAL: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
thread_local! {
    static LOCAL: Cell<[u64; 5]> = const { Cell::new([0; 5]) };
}
impl Coverage {
    pub(super) fn record(self, carried: u64, entries: u64) {
        LOCAL.with(|local| {
            let mut counts = local.get();
            for (sum, v) in
                counts
                    .iter_mut()
                    .zip([1, entries, carried, self.published, self.resolved])
            {
                *sum += v;
            }
            if counts[0] == 256 {
                for (total, v) in TOTAL.iter().zip(counts) {
                    total.fetch_add(v, Relaxed);
                }
                counts = [0; 5];
            }
            local.set(counts);
        });
    }
}

pub(crate) fn report(frames: f64) {
    let [tables, entries, carried, published, resolved] =
        TOTAL.each_ref().map(|v| v.swap(0, Relaxed));
    if tables > 0 {
        let fed = entries - carried - published - resolved;
        tracing::info!(
            frames,
            tables,
            entries,
            carried,
            published,
            fed,
            resolved,
            "transient table totals (LARP_TABLE_PUBLISHED)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_word_defers_unread_access_and_preserves_ready_lifetimes() {
        let e = materialize(31, false, None, || panic!("unread view accessed")).unwrap();
        assert!(e.owed && e.word == 31);
        for lifetime in [Lasts::Counts, Lasts::Opening, Lasts::List] {
            let e = materialize(32, true, Some(lifetime), || panic!("repeated access")).unwrap();
            assert!(!e.owed && e.lasts == lifetime && e.word == 32);
        }
    }

    #[test]
    fn first_read_runs_once_and_a_replaced_backing_falls_back() {
        let mut calls = 0;
        let e = materialize(33, true, None, || {
            calls += 1;
            Some(Some(Lasts::Opening))
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert!(!e.owed && e.lasts == Lasts::Opening);
        assert!(materialize(33, true, None, || None).is_none());
        assert!(materialize(33, true, None, || Some(None)).unwrap().owed);
    }
}
