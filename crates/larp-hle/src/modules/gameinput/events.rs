//! The mouse's window messages kept for the poll thread, which looks every 8 ms: the messages
//! come on another thread, and after a stall of it in one burst.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Mouse buttons by bit (below [`BUTTONS`]). One word, so that a message and a poll cannot
/// interleave: held now, down at the last poll, and presses no poll has shown yet.
pub(super) struct Clicks(AtomicU64);

const BUTTONS: u32 = 8;
const SHOWN: u32 = 8;
const PRESSES: u32 = 16;
const EACH: u32 = 4;
/// The most presses of a button kept.
const MOST: u64 = 8;
const LOW: u64 = (1 << BUTTONS) - 1;

impl Clicks {
    pub(super) const fn new() -> Self {
        Clicks(AtomicU64::new(0))
    }

    fn change(&self, f: impl Fn(u64) -> u64) -> u64 {
        self.0.fetch_update(Relaxed, Relaxed, |v| Some(f(v))).unwrap_or_default()
    }

    /// The buttons of `bits` went down.
    pub(super) fn down(&self, bits: u32) {
        self.change(|v| {
            let mut v = v | u64::from(bits) & LOW;
            for i in (0..BUTTONS).filter(|i| bits >> i & 1 != 0) {
                let at = PRESSES + EACH * i;
                if v >> at & 15 < MOST {
                    v += 1 << at;
                }
            }
            v
        });
    }

    /// The buttons of `bits` came up.
    pub(super) fn up(&self, bits: u32) {
        self.change(|v| v & !(u64::from(bits) & LOW));
    }

    pub(super) fn held(&self) -> u32 {
        (self.0.load(Relaxed) & LOW) as u32
    }

    /// Lets go of every button and of the presses.
    pub(super) fn clear(&self) {
        self.0.store(0, Relaxed);
    }

    /// Lets go of the presses not shown yet: the buttons held stay so.
    pub(super) fn forget_presses(&self) {
        self.change(|v| v & (LOW | LOW << SHOWN));
    }

    /// The buttons one poll shows: those held, and each press for one poll at least with one
    /// without it before the next, so that clicks whose messages came in one burst stay clicks
    /// of their own (`super::taps` keeps them for the title).
    pub(super) fn poll(&self) -> u32 {
        let next = |v: u64| {
            let (held, shown) = (v & LOW, v >> SHOWN & LOW);
            let (mut show, mut left) = (held, v >> PRESSES);
            for i in 0..BUTTONS {
                if left >> (EACH * i) & 15 == 0 {
                    continue;
                }
                if shown >> i & 1 != 0 {
                    show &= !(1 << i);
                } else {
                    show |= 1 << i;
                    left -= 1 << (EACH * i);
                }
            }
            held | show << SHOWN | left << PRESSES
        };
        (next(self.change(next)) >> SHOWN & LOW) as u32
    }
}

/// Mouse motion since it was last taken. One word (right in the low half, down in the high), so
/// that a poll takes both axes of a packet or neither.
pub(super) struct Motion(AtomicU64);

fn pack(x: i32, y: i32) -> u64 {
    u64::from(y as u32) << 32 | u64::from(x as u32)
}

fn unpack(v: u64) -> (i32, i32) {
    (v as u32 as i32, (v >> 32) as u32 as i32)
}

impl Motion {
    pub(super) const fn new() -> Self {
        Motion(AtomicU64::new(0))
    }

    pub(super) fn add(&self, dx: i32, dy: i32) {
        let _ = self.0.fetch_update(Relaxed, Relaxed, |v| {
            let (x, y) = unpack(v);
            Some(pack(x.wrapping_add(dx), y.wrapping_add(dy)))
        });
    }

    pub(super) fn take(&self) -> (i32, i32) {
        unpack(self.0.swap(0, Relaxed))
    }

    pub(super) fn clear(&self) {
        self.0.store(0, Relaxed);
    }

    #[cfg(test)]
    pub(super) fn now(&self) -> (i32, i32) {
        unpack(self.0.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: u32 = 1;
    const R: u32 = 2;

    #[test]
    fn a_held_button_is_down_until_it_is_up() {
        let c = Clicks::new();
        c.down(L);
        assert_eq!([c.poll(), c.poll(), c.poll()], [L, L, L]);
        c.up(L);
        assert_eq!([c.poll(), c.poll()], [0, 0]);
    }

    #[test]
    fn clicks_in_one_burst_stay_clicks_of_their_own() {
        let c = Clicks::new();
        for _ in 0..3 {
            c.down(L);
            c.up(L);
        }
        c.down(R);
        let seen: Vec<u32> = (0..7).map(|_| c.poll()).collect();
        assert_eq!(seen, [L | R, R, L | R, R, L | R, R, R]);
    }

    #[test]
    fn let_go_and_pressed_again_between_two_polls_shows_the_release() {
        let c = Clicks::new();
        c.down(L);
        assert_eq!(c.poll(), L);
        c.up(L);
        c.down(L);
        assert_eq!([c.poll(), c.poll(), c.poll()], [0, L, L]);
    }

    #[test]
    fn presses_are_capped_and_forgotten() {
        let c = Clicks::new();
        for _ in 0..40 {
            c.down(L | 1 << 7);
            c.up(L | 1 << 7);
        }
        let shown = (0..60).filter(|_| c.poll() == L | 1 << 7).count();
        assert_eq!(shown as u64, MOST);
        c.down(L);
        c.up(L);
        c.down(R);
        c.forget_presses();
        assert_eq!((c.poll(), c.held()), (R, R));
        c.clear();
        assert_eq!(c.poll(), 0);
    }

    /// Clicks on one thread, polls on another: every click is one rise at the polls.
    #[test]
    fn no_click_is_lost_or_doubled_beside_the_polls() {
        let c = Clicks::new();
        let done = std::sync::atomic::AtomicBool::new(false);
        let clicks = 20_000;
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..clicks {
                    // (Never more waiting than are kept.)
                    while c.0.load(Relaxed) >> PRESSES & 15 >= MOST - 1 {
                        std::hint::spin_loop();
                    }
                    c.down(L);
                    c.up(L);
                }
                done.store(true, std::sync::atomic::Ordering::Release);
            });
            let (mut rises, mut was) = (0, 0);
            loop {
                let last = done.load(std::sync::atomic::Ordering::Acquire) && c.0.load(Relaxed) >> PRESSES == 0;
                let now = c.poll();
                rises += u32::from(now & !was != 0);
                was = now;
                if last {
                    break;
                }
            }
            assert_eq!(rises, clicks);
        });
    }

    #[test]
    fn motion_adds_both_axes_and_is_taken_once() {
        let m = Motion::new();
        m.add(-3, 5);
        m.add(1, -9);
        assert_eq!(m.now(), (-2, -4));
        assert_eq!(m.take(), (-2, -4));
        assert_eq!(m.take(), (0, 0));
    }
}
