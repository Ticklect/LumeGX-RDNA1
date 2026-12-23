//! What frame generation's lists name is let go only when their fence says they
//! have run ([`crate::dlssfg`]): bounded waits that give up keep it, and read the
//! fence again later. Plain logic, no card. From clancy-larp (ExzoTikStyle,
//! GPL-3.0-or-later).

/// A fence reads as all bits set once its device is removed: no value reached.
pub(crate) fn removed(completed: u64) -> bool {
    completed == u64::MAX
}

/// Whether the fence that reads `completed` reached `value`.
pub(crate) fn reached(completed: u64, value: u64) -> bool {
    !removed(completed) && completed >= value
}

/// How a wait for our lists ended.
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub(crate) enum Drained {
    Reached,
    TimedOut,
    DeviceRemoved,
}

/// Waits until the fence, read by `completed`, reaches `sent`, while
/// `keep_waiting` says so (it sleeps between two reads). A value given up on is
/// noted in `gave_up`: asked for again it is only read, not waited for.
pub(crate) fn wait(
    sent: u64,
    gave_up: &mut Option<u64>,
    mut completed: impl FnMut() -> u64,
    mut keep_waiting: impl FnMut() -> bool,
) -> Drained {
    loop {
        // (Before the limit is asked, so that it is read once more behind it.)
        let more = *gave_up != Some(sent) && keep_waiting();
        let done = completed();
        if removed(done) {
            return Drained::DeviceRemoved;
        }
        if reached(done, sent) {
            *gave_up = None;
            return Drained::Reached;
        }
        if !more {
            *gave_up = Some(sent);
            return Drained::TimedOut;
        }
    }
}

/// What `slot` holds, taken out if `wait` says our lists have run; else it stays
/// there with all it holds, and false.
pub(crate) fn take<T>(slot: &mut Option<T>, wait: impl FnOnce(&mut T) -> Drained) -> bool {
    let Some(owner) = slot.as_mut() else { return true };
    if wait(owner) != Drained::Reached {
        return false;
    }
    *slot = None;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn only_a_reached_fence_lets_go() {
        let thing = Arc::new(());
        let live = Arc::downgrade(&thing);
        let mut slot = Some((thing, None));
        let mut waits = 0;
        assert!(!take(&mut slot, |(_, gave_up)| wait(7, gave_up, || 5, || {
            waits += 1;
            waits < 3
        })));
        assert_eq!(waits, 3);
        assert!(live.upgrade().is_some());
        // The same value is read again, not waited for.
        assert!(!take(&mut slot, |(_, gave_up)| wait(7, gave_up, || 6, || panic!("waits again"))));
        assert!(live.upgrade().is_some());
        assert!(take(&mut slot, |(_, gave_up)| wait(7, gave_up, || 7, || panic!("waits again"))));
        assert!(live.upgrade().is_none() && slot.is_none());
        // Nothing held: nothing to wait for.
        assert!(take(&mut slot, |_| panic!("nothing to wait for")));
    }

    #[test]
    fn a_removed_device_lets_nothing_go() {
        let mut reads = [4, u64::MAX].into_iter();
        let mut slot = Some(());
        assert!(!take(&mut slot, |()| {
            let ended = wait(5, &mut None, || reads.next().unwrap(), || true);
            assert_eq!(ended, Drained::DeviceRemoved);
            ended
        }));
        assert!(slot.is_some());
        assert!(!reached(u64::MAX, 0) && reached(6, 5) && !reached(4, 5));
    }

    #[test]
    fn a_later_value_is_waited_for_again_and_the_limit_reads_once_more() {
        let mut gave_up = Some(2);
        let mut reads = [2, 3].into_iter();
        assert_eq!(wait(3, &mut gave_up, || reads.next().unwrap(), || true), Drained::Reached);
        assert_eq!(gave_up, None);
        assert_eq!(wait(4, &mut gave_up, || 4, || false), Drained::Reached);
    }
}
