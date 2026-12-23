//! A removed D3D12 device reports UINT64_MAX, not a completed fence ticket.
//! Only values validated by this type may release resources or recycle allocators.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Completion(u64);

impl Completion {
    pub(super) fn observed(raw: u64) -> Option<Self> {
        (raw != u64::MAX).then_some(Self(raw))
    }

    pub(super) fn retires(self, submitted: u64) -> bool {
        self.0 >= submitted
    }

    pub(super) fn reap<T>(self, held: &mut Vec<(u64, T)>) {
        held.retain(|(ticket, _)| !self.retires(*ticket));
    }
}

pub(super) fn next_ticket(last: u64) -> Option<u64> {
    last.checked_add(1).filter(|ticket| *ticket != u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Hold<'a>(&'a Cell<u32>);
    impl Drop for Hold<'_> {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }

    #[test]
    fn a_removal_cannot_authorise_retiring_even_one_handle() {
        let dropped = Cell::new(0);
        let mut held = vec![(3, Hold(&dropped)), (4, Hold(&dropped))];
        for raw in [u64::MAX, 0, 2] {
            if let Some(landed) = Completion::observed(raw) { landed.reap(&mut held); }
            assert_eq!(dropped.get(), 0);
        }
        Completion::observed(3).unwrap().reap(&mut held);
        assert_eq!(dropped.get(), 1);
        assert!(!Completion::observed(3).unwrap().retires(4));
        assert!(Completion::observed(4).unwrap().retires(4));
        Completion::observed(4).unwrap().reap(&mut held);
        assert_eq!(dropped.get(), 2);
    }

    #[test]
    fn a_successful_event_wake_is_not_by_itself_retirement() {
        let wanted = 7;
        let wake_check = |raw| Completion::observed(raw).is_some_and(|v| v.retires(wanted));
        assert!(!wake_check(6));
        assert!(!wake_check(u64::MAX));
        assert!(wake_check(7));
        assert!(wake_check(8));
    }

    #[test]
    fn a_submitted_ticket_can_never_wrap_or_collide_with_the_sentinel() {
        assert_eq!(next_ticket(0), Some(1));
        assert_eq!(next_ticket(u64::MAX - 2), Some(u64::MAX - 1));
        assert_eq!(next_ticket(u64::MAX - 1), None);
        assert_eq!(next_ticket(u64::MAX), None);
    }
}
