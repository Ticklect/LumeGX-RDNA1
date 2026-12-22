//! Skipping the title's intro movie (`LARP_SKIP_INTRO=1`). The title's own
//! Bink DLL opens the movie as before and decodes its first frame, but the
//! movie is then put on its last frame and no other is decoded, so the
//! title's own end-of-movie check ends it at once. The first frame is
//! decoded because the title draws the movie's planes until it ends: never
//! written, they are zeros, which as YUV is a green screen.
//!
//! The title opens its movies from memory, so no name reaches the DLL: the
//! intro is the first movie, and skipped only when its size and length are
//! the intro's ([`SIZE`]). Unless asked for, nothing is wrapped.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_loader::{ImportResolver, Provenance, Resolution};
use larp_pe::ImportSymbol;

/// The intro's width, height and frame count; the title's other movies are
/// 1920x1080.
const SIZE: (u32, u32, u32) = (3840, 2160, 450);

/// The start of the player's movie structure (`HBINK` points at it).
#[repr(C)]
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    /// The frame shown now, from 1.
    frame: u32,
    last_frame: u32,
}

/// The exports the title's player loop calls on an open movie, all of this
/// shape or with fewer arguments.
type Export = extern "system" fn(*mut Movie, usize, usize, usize) -> usize;

/// Each with its wrapper, which is given its place here and what it answers
/// for the skipped movie: no waiting, nothing to skip, no moving off the last
/// frame, and a decode started and finished at once.
const WRAPPED: [(&str, Export); 8] = [
    ("BinkClose", close),
    ("BinkWait", call::<1, 0>),
    ("BinkShouldSkip", call::<2, 0>),
    ("BinkDoFrame", call::<3, 0>),
    ("BinkDoFrameAsyncMulti", call::<4, 1>),
    ("BinkDoFrameAsyncWait", call::<5, 1>),
    ("BinkNextFrame", call::<6, 0>),
    ("BinkGoto", call::<7, 0>),
];

/// `BinkNextFrame`'s place in [`WRAPPED`]: the call that starts the skip.
const NEXT: usize = 6;

/// The DLL's own address of each.
static ORIGINALS: [OnceLock<usize>; 8] = [const { OnceLock::new() }; 8];
static INTRO: Intro = Intro(OnceLock::new(), AtomicBool::new(false));

/// Set by the first movie seen: its handle while it is the intro and open,
/// else 0; and whether its first frame is behind it.
struct Intro(OnceLock<AtomicUsize>, AtomicBool);

impl Intro {
    /// Whether the DLL is left out of a call for `movie`: it is the intro and
    /// its first frame was decoded and shown, which the title says by going
    /// to the next (`next`). It is then (kept) on its last frame.
    fn skips(&self, movie: *mut Movie, next: bool) -> bool {
        if movie.is_null() {
            return false;
        }
        let intro = self.0.get_or_init(|| {
            // SAFETY: the title passes the handle the DLL opened.
            let (width, height, frames) =
                unsafe { ((*movie).width, (*movie).height, (*movie).frames) };
            let skip = (width, height, frames) == SIZE;
            tracing::info!(width, height, frames, skip, "first Bink movie");
            AtomicUsize::new(if skip { movie as usize } else { 0 })
        });
        let skip = intro.load(Ordering::Relaxed) == movie as usize
            && (self.1.load(Ordering::Relaxed) || next && !self.1.swap(true, Ordering::Relaxed));
        if skip {
            // SAFETY: as above; the DLL does not run for this movie any more,
            // except to close it.
            unsafe {
                (*movie).frame = SIZE.2;
                (*movie).last_frame = SIZE.2;
            }
        }
        skip
    }

    /// A later movie may be opened at the same address.
    fn closed(&self, movie: *mut Movie) {
        if let Some(intro) = self.0.get() {
            let _ = intro.compare_exchange(movie as usize, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

fn original(i: usize) -> Export {
    let address = *ORIGINALS[i].get().expect("bound before its wrapper");
    // SAFETY: the address of an export of this shape (see `WRAPPED`).
    unsafe { std::mem::transmute::<usize, Export>(address) }
}

extern "system" fn call<const I: usize, const SKIPPED: usize>(
    movie: *mut Movie,
    a: usize,
    b: usize,
    c: usize,
) -> usize {
    if INTRO.skips(movie, I == NEXT) {
        SKIPPED
    } else {
        original(I)(movie, a, b, c)
    }
}

extern "system" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    INTRO.closed(movie);
    original(0)(movie, a, b, c)
}

/// What an import of `name` from the Bink DLL is bound to, found at `address`.
fn wrap(name: &str, address: usize) -> usize {
    match WRAPPED.iter().position(|(n, _)| *n == name) {
        Some(i) if *ORIGINALS[i].get_or_init(|| address) == address => WRAPPED[i].1 as usize,
        _ => address,
    }
}

/// Resolves through `inner`, with the title's Bink exports wrapped when
/// `LARP_SKIP_INTRO` asks for it.
pub struct SkipIntro<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipIntro<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let mut found = self.inner.resolve(dll, symbol);
        if let (
            Resolution::Found {
                address,
                provenance: Provenance::Title,
            },
            ImportSymbol::Name { name, .. },
        ) = (&mut found, symbol)
            && dll.eq_ignore_ascii_case("bink2scarlett.dll")
            && std::env::var("LARP_SKIP_INTRO").is_ok_and(|v| v.trim() == "1")
        {
            *address = wrap(name, *address);
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie((width, height, frames): (u32, u32, u32)) -> Movie {
        Movie {
            width,
            height,
            frames,
            frame: 1,
            last_frame: 0,
        }
    }

    #[test]
    fn only_a_first_movie_like_the_intro_is_skipped() {
        let intro = Intro(OnceLock::new(), AtomicBool::new(false));
        let (mut first, mut again) = (movie(SIZE), movie(SIZE));
        assert!(
            !intro.skips(std::ptr::null_mut(), true),
            "a failed open is no movie"
        );
        // Its first frame is the DLL's, to the title's step to the next.
        assert!(!intro.skips(&mut first, false) && !intro.skips(&mut first, false));
        assert_eq!((first.frame, first.last_frame), (1, 0));
        assert!(intro.skips(&mut first, true) && intro.skips(&mut first, false));
        assert_eq!((first.frame, first.last_frame), (450, 450));
        assert!(!intro.skips(&mut again, true));
        // Another movie at the address of the closed one plays.
        intro.closed(&mut again);
        assert!(intro.skips(&mut first, false));
        intro.closed(&mut first);
        assert!(!intro.skips(&mut first, true));

        for size in [(1920, 1080, 450), (3840, 2160, 449)] {
            let intro = Intro(OnceLock::new(), AtomicBool::new(false));
            let (mut other, mut late) = (movie(size), movie(SIZE));
            assert!(
                !intro.skips(&mut other, true) && !intro.skips(&mut late, true),
                "{size:?}"
            );
            assert_eq!((other.frame, late.frame), (1, 1));
        }
    }

    #[test]
    fn the_dll_is_called_for_every_movie_but_the_intro() {
        extern "system" fn dll<const N: usize>(
            _: *mut Movie,
            a: usize,
            b: usize,
            c: usize,
        ) -> usize {
            N + a + b + c
        }
        let dlls: [Export; 8] = [
            dll::<10>, dll::<20>, dll::<30>, dll::<40>, dll::<50>, dll::<60>, dll::<70>, dll::<80>,
        ];
        let bound: Vec<Export> = std::iter::zip(WRAPPED, dlls)
            .map(|((name, _), f)| {
                let address = wrap(name, f as usize);
                assert_ne!(address, f as usize, "{name}");
                // SAFETY: a wrapper of this type.
                unsafe { std::mem::transmute::<usize, Export>(address) }
            })
            .collect();
        // Another export, and one of a second DLL, stay as they are.
        assert_eq!(wrap("BinkPause", 0x1000), 0x1000);
        assert_eq!(wrap("BinkWait", 0x1000), 0x1000);

        let (mut intro, mut menu) = (movie(SIZE), movie((1920, 1080, 120)));
        let answers = |m: *mut Movie| bound[1..].iter().map(|f| f(m, 1, 2, 3)).collect::<Vec<_>>();
        // The first frame is the DLL's, up to the step to the next.
        assert_eq!(answers(&mut intro), [26, 36, 46, 56, 66, 0, 0]);
        assert_eq!((intro.frame, intro.last_frame), (450, 450));
        assert_eq!(answers(&mut intro), [0, 0, 0, 1, 1, 0, 0]);
        assert_eq!(answers(&mut menu), [26, 36, 46, 56, 66, 76, 86]);
        assert_eq!(
            bound[0](&mut intro, 1, 2, 3),
            16,
            "the DLL closes the intro too"
        );
        assert_eq!(answers(&mut intro), [26, 36, 46, 56, 66, 76, 86]);
    }
}
