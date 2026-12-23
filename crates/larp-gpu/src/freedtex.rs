//! Who last had a texture that is gone, for the report of a lost card
//! (`Host::removal_data`). A page fault inside a freed texture says that
//! something the card ran still read it, and nothing of who let it go or
//! where it was last to be seen. With host objects named
//! ([`crate::host::names_on`]: device-removed data, on by itself after a crash
//! of the card) each texture has a number at the end of its name, and under
//! that number stand
//!
//! * the view slot that held it last, noted as the slot takes something else,
//! * the title's command list that named it last, noted as the list is reset
//!   (all its submissions are done then), with its submission,
//! * when its owner let it go.
//!
//! Each with the frame and the submissions started and finished then. Nothing
//! is noted at a draw or a bind, and without names nothing at all.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_BUFFER, ID3D12Resource};
use windows::core::GUID;

/// The texture's private data that holds its number.
const NUMBER: GUID = GUID::from_u128(0x5c1f_2a37_90d4_4be1_a6c3_77d0_21e8_4f9b);

/// The most textures and lists told of; the oldest go first.
const MOST: usize = 1 << 16;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct When {
    frame: u64,
    started: u64,
    finished: u64,
}

impl When {
    fn now() -> When {
        When { frame: crate::frame::current(), started: crate::host::started(), finished: crate::host::finished() }
    }
}

impl std::fmt::Display for When {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "in frame {}, submissions started {}, finished {}", self.frame, self.started, self.finished)
    }
}

#[derive(Default)]
struct Row {
    /// The slot, and when it took something else.
    slot: Option<(u32, When)>,
    /// The list, its submission (0: not known), and when it was reset.
    list: Option<(u64, u64, When)>,
    let_go: Option<When>,
}

struct Book {
    rows: BTreeMap<u64, Row>,
    /// The submission each list went in, until it is reset.
    sent: BTreeMap<u64, u64>,
}

impl Book {
    const fn new() -> Book {
        Book { rows: BTreeMap::new(), sent: BTreeMap::new() }
    }

    fn row(&mut self, number: u64) -> &mut Row {
        while self.rows.len() > MOST {
            self.rows.pop_first();
        }
        self.rows.entry(number).or_default()
    }

    fn sent(&mut self, list: u64, submission: u64) {
        while self.sent.len() > MOST {
            self.sent.pop_first();
        }
        self.sent.insert(list, submission);
    }

    fn reset(&mut self, list: u64, textures: impl Iterator<Item = u64>, when: When) {
        let submission = self.sent.remove(&list).unwrap_or(0);
        for number in textures {
            self.row(number).list = Some((list, submission, when));
        }
    }

    /// What is known of the texture an object of `name` was; nothing for one without a number.
    fn said(&self, name: &str) -> Option<String> {
        let number: u64 = name.rsplit_once(" #")?.1.parse().ok()?;
        let row = self.rows.get(&number);
        let slot = match row.and_then(|r| r.slot) {
            Some((slot, when)) => format!("last view slot {slot}, which let it go {when}"),
            None => "no view slot let it go".to_owned(),
        };
        let list = match row.and_then(|r| r.list) {
            Some((list, 0, when)) => format!("last list that named it {list:#x}, not submitted, reset {when}"),
            Some((list, submission, when)) => {
                format!("last list that named it {list:#x} of submission {submission}, reset {when}")
            }
            None => "no reset list had named it".to_owned(),
        };
        let owner = match row.and_then(|r| r.let_go) {
            Some(when) => format!("its owner let it go {when}"),
            None => "its owner was not seen to let it go".to_owned(),
        };
        Some(format!("#{number}: {slot}; {list}; {owner}"))
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book::new());

fn book() -> std::sync::MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

fn on() -> bool {
    crate::host::names_on()
}

fn number_of(texture: &ID3D12Resource) -> Option<u64> {
    let (mut number, mut size) = (0u64, 8u32);
    // SAFETY: a live object; at most `size` bytes are written.
    unsafe { texture.GetPrivateData(&NUMBER, &mut size, Some((&raw mut number).cast())) }.ok()?;
    (size == 8 && number != 0).then_some(number)
}

/// The number of `resource`, given now if it has none; none for a buffer. For its name.
pub(crate) fn number(resource: &ID3D12Resource) -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    // SAFETY: a plain query of a live object.
    if unsafe { resource.GetDesc() }.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return None;
    }
    number_of(resource).or_else(|| {
        let number = NEXT.fetch_add(1, Relaxed);
        // SAFETY: the 8 bytes are copied.
        unsafe { resource.SetPrivateData(&NUMBER, 8, Some((&raw const number).cast())) }.ok()?;
        Some(number)
    })
}

/// View slot `slot` takes something else than `old`.
pub(crate) fn slot_let_go(slot: u32, old: &ID3D12Resource) {
    if on()
        && let Some(number) = number_of(old)
    {
        book().row(number).slot = Some((slot, When::now()));
    }
}

/// `texture`'s owner has no more use for it.
pub(crate) fn owner_let_go(texture: &ID3D12Resource) {
    if on()
        && let Some(number) = number_of(texture)
    {
        book().row(number).let_go = Some(When::now());
    }
}

/// List `list` goes in submission `submission`.
pub(crate) fn sent(list: u64, submission: u64) {
    if on() {
        book().sent(list, submission);
    }
}

/// List `list`, which named `textures`, is reset.
pub(crate) fn list_reset<'a>(list: u64, textures: impl FnOnce() -> Vec<&'a ID3D12Resource>) {
    if on() {
        let numbers: Vec<u64> = textures().into_iter().filter_map(number_of).collect();
        book().reset(list, numbers.into_iter(), When::now());
    }
}

/// For the report: what is known of the freed objects of `names`, and where the run stands.
pub(crate) fn said<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let said: Vec<String> = {
        // (A report must not wait for a thread that stopped with the lock.)
        let Ok(book) = BOOK.try_lock() else { return String::new() };
        names.filter_map(|n| book.said(n)).collect()
    };
    if said.is_empty() {
        return String::new();
    }
    format!("; the freed texture {} (now {})", said.join("; "), When::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(frame: u64) -> When {
        When { frame, started: frame * 10 + 2, finished: frame * 10 }
    }

    #[test]
    fn a_freed_texture_is_told_of_by_its_number() {
        let mut b = Book::new();
        b.row(7).slot = Some((40, at(1)));
        b.row(7).slot = Some((41, at(3)));
        b.row(7).let_go = Some(at(2));
        b.sent(0x99, 21);
        b.reset(0x99, [7, 8].into_iter(), at(4));
        b.reset(0x9a, [8].into_iter(), at(5));
        assert_eq!(
            b.said("texture 2048x2048 f71 flags 0x0 #7").unwrap(),
            "#7: last view slot 41, which let it go in frame 3, submissions started 32, finished 30; last list that named it \
             0x99 of submission 21, reset in frame 4, submissions started 42, finished 40; its owner let it go in frame 2, \
             submissions started 22, finished 20"
        );
        assert!(b.said("texture #8").unwrap().contains("0x9a, not submitted"));
        assert!(b.said("texture #9").unwrap().starts_with("#9: no view slot let it go; no reset list had named it;"));
        assert_eq!(b.said("a heap"), None);
        assert_eq!(b.said("unnamed"), None);
        assert!(b.sent.is_empty(), "a reset list is forgotten");
    }

    #[test]
    fn the_book_stays_small() {
        let mut b = Book::new();
        for n in 0..MOST as u64 + 100 {
            b.row(n).let_go = Some(at(n));
            b.sent(n, n);
        }
        assert!(b.rows.len() <= MOST + 1 && b.sent.len() <= MOST + 1);
        assert!(b.rows.contains_key(&(MOST as u64 + 99)) && !b.rows.contains_key(&0));
    }
}
