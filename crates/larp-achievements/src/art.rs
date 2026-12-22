//! The achievements' pictures: a drawing and a frame of our own for each, printed in the colours
//! of a Vice City evening.
//!
//! `art/<number>.png` is the ink alone (grey, white where it covers), so that one small file
//! gives the picture at any size, in colour once it is earned and in grey before.

use std::io::Cursor;

/// The picture of a secret one not earned yet, and of several earned at once (also of one the
/// list does not know).
pub const LOCK: u32 = 0;
pub const SEVERAL: u32 = 56;

/// The files' side.
const SIDE: usize = 256;

macro_rules! files {
    ($($n:literal)*) => { &[$(include_bytes!(concat!("../art/", $n, ".png"))),*] };
}
/// By number.
#[rustfmt::skip]
const FILES: &[&[u8]] = files!(
    "00" "01" "02" "03" "04" "05" "06" "07" "08" "09" "10" "11" "12" "13" "14" "15" "16" "17" "18" "19"
    "20" "21" "22" "23" "24" "25" "26" "27" "28" "29" "30" "31" "32" "33" "34" "35" "36" "37" "38" "39"
    "40" "41" "42" "43" "44" "45" "46" "47" "48" "49" "50" "51" "52" "53" "54" "55" "56"
);

/// A colour from top to bottom: evenly spaced stops.
type Fade = &'static [[u8; 3]];
/// Cobalt, violet, magenta, coral, burnt orange.
const NEON: Fade = &[[0x3B, 0x63, 0xD6], [0x9B, 0x55, 0xC6], [0xF6, 0x48, 0xAC], [0xEB, 0x6A, 0x7C], [0xE2, 0x8F, 0x48]];
/// Polished metal: light and shade by turns.
const GOLD: Fade = &[[0xFF, 0xEE, 0xB0], [0xF2, 0xB0, 0x33], [0xFF, 0xDC, 0x78], [0xD8, 0x86, 0x1C], [0xFF, 0xCF, 0x62]];
const ICE: Fade = &[[0xF2, 0xFD, 0xFF], [0x86, 0xCF, 0xFA], [0xD4, 0xF5, 0xFF], [0x62, 0x9F, 0xE8], [0xB4, 0xE8, 0xFF]];
const NIGHT: Fade = &[[0x15, 0x0A, 0x2B], [0x1F, 0x0B, 0x36]];
const GREY: Fade = &[[0x5C, 0x64, 0x70], [0x78, 0x80, 0x8B]];
const DARK: Fade = &[[0x16, 0x19, 0x20], [0x1D, 0x21, 0x29]];

/// The colour of a fade at `t` (0 top, 1 bottom).
fn at(fade: Fade, t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0) * (fade.len() - 1) as f32;
    let i = (t as usize).min(fade.len() - 2);
    std::array::from_fn(|c| {
        let (a, b) = (f32::from(fade[i][c]), f32::from(fade[i + 1][c]));
        a + (b - a) * (t - i as f32)
    })
}

/// What the frame of an earned one is printed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Print {
    /// The evening's colours, as the drawing.
    Neon,
    Gold,
    Ice,
}

impl Print {
    fn fade(self) -> Fade {
        match self {
            Print::Neon => NEON,
            Print::Gold => GOLD,
            Print::Ice => ICE,
        }
    }

    /// Its colour at `t` of the frame's height (0 top, 1 bottom).
    pub fn colour(self, t: f32) -> [u8; 3] {
        at(self.fade(), t).map(|v| v.round() as u8)
    }
}

/// Whether a place of the files' is the frame's and not the drawing's: a border and a thin rule
/// inside it, stepped at the corners.
fn framed(x: f32, y: f32) -> bool {
    let [x, y] = [x, y].map(|v| v.min(SIDE as f32 - v));
    x.min(y) < 21.0 || (x.min(y) < 30.0 && x.max(y) < 38.0)
}

/// How much of each of `to` pixels every one of the files' covers: (the first, their shares).
fn shares(to: usize) -> Vec<(usize, Vec<f32>)> {
    // Never less than one pixel of the file's: a bigger picture repeats them.
    let (step, wide) = (SIDE as f32 / to as f32, (SIDE as f32 / to as f32).max(1.0));
    (0..to)
        .map(|i| {
            let mid = (i as f32 + 0.5) * step;
            let (a, b) = ((mid - wide / 2.0).max(0.0), (mid + wide / 2.0).min(SIDE as f32));
            let (first, last) = (a as usize, (b.ceil() as usize).min(SIDE));
            let part: Vec<f32> = (first..last).map(|p| ((p + 1) as f32).min(b) - (p as f32).max(a)).collect();
            let all: f32 = part.iter().sum();
            (first, part.into_iter().map(|p| p / all).collect())
        })
        .collect()
}

/// The ink of a file, 0 to 255; none if the file is not as it was built in.
fn ink(id: u32) -> Option<Vec<u8>> {
    let file = FILES.get(id as usize).unwrap_or(&FILES[SEVERAL as usize]);
    let mut decoder = png::Decoder::new(Cursor::new(*file));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().ok()?;
    let mut out = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut out).ok()?;
    let as_built = (info.width as usize, info.height as usize) == (SIDE, SIDE) && info.color_type == png::ColorType::Grayscale && info.bit_depth == png::BitDepth::Eight;
    as_built.then_some(out)
}

/// The picture of achievement `id` (or [`LOCK`], [`SEVERAL`]), `side` pixels wide and high, as
/// RGB rows from the top; `earned` ones are in colour.
pub fn picture(id: u32, side: u32, earned: bool) -> Vec<[u8; 3]> {
    if earned { printed(id, side, NEON, NEON, NIGHT) } else { printed(id, side, GREY, GREY, DARK) }
}

/// The picture of an earned one with its frame in `print`.
pub fn picture_in(id: u32, side: u32, print: Print) -> Vec<[u8; 3]> {
    printed(id, side, NEON, print.fade(), NIGHT)
}

fn printed(id: u32, side: u32, paint: Fade, frame: Fade, ground: Fade) -> Vec<[u8; 3]> {
    let side = (side as usize).max(1);
    let ink = ink(id).unwrap_or_else(|| vec![0; SIDE * SIDE]);
    let shares = shares(side);
    let mut out = Vec::with_capacity(side * side);
    for (y, (top, rows)) in shares.iter().enumerate() {
        // The rows that make this one, added up, then the columns.
        let mut line = [0f32; SIDE];
        for (r, part) in rows.iter().enumerate() {
            let row = &ink[(top + r) * SIDE..][..SIDE];
            line.iter_mut().zip(row).for_each(|(l, &v)| *l += f32::from(v) / 255.0 * part);
        }
        let t = (y as f32 + 0.5) / side as f32;
        let (paint, frame, ground) = (at(paint, t), at(frame, t), at(ground, t));
        out.extend(shares.iter().enumerate().map(|(x, (left, columns))| {
            let paint = if framed((x as f32 + 0.5) / side as f32 * SIDE as f32, t * SIDE as f32) { frame } else { paint };
            let cover: f32 = columns.iter().zip(&line[*left..]).map(|(part, v)| part * v).sum();
            std::array::from_fn(|c| (ground[c] + (paint[c] - ground[c]) * cover).round() as u8)
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_achievement_has_a_picture_of_its_own() {
        let mut seen = std::collections::BTreeSet::new();
        assert_eq!(FILES.len(), crate::LIST.len() + 2);
        for id in (0..=SEVERAL).filter(|&id| id == LOCK || id == SEVERAL || crate::by_id(id).is_some()) {
            let ink = ink(id).unwrap_or_else(|| panic!("{id}: not a grey {SIDE} px PNG"));
            let covered = ink.iter().filter(|&&v| v > 127).count() * 100 / ink.len();
            assert!((20..70).contains(&covered), "{id}: {covered}% ink");
            assert!(seen.insert(ink), "{id}: the same picture as another");
        }
        assert_eq!(seen.len(), FILES.len());
    }

    #[test]
    fn a_picture_has_its_size_and_its_colours() {
        for side in [1, 40, 54, 80, 160, 256, 300] {
            assert_eq!(picture(1, side, true).len(), (side * side) as usize);
        }
        let p = picture(13, 64, true);
        // The frame at the top is cobalt, at the bottom orange; the ground beside the drawing dark.
        let near = |p: [u8; 3], c: [u8; 3]| p.iter().zip(c).all(|(a, b)| a.abs_diff(b) < 40);
        assert!(near(p[20], NEON[0]) && near(p[64 * 63 + 32], NEON[4]), "{:?} {:?}", p[20], p[64 * 63 + 32]);
        let grey = |p: &[[u8; 3]]| p.iter().all(|c| c.iter().max().unwrap() - c.iter().min().unwrap() < 24);
        assert!(grey(&picture(13, 64, false)) && !grey(&p));
        assert_eq!(picture(900, 64, true), picture(SEVERAL, 64, true), "one the list does not know");
    }

    #[test]
    fn a_gold_one_has_a_gold_frame_and_the_same_drawing() {
        let (neon, gold) = (picture(13, 256, true), picture_in(13, 256, Print::Gold));
        assert_eq!(picture_in(13, 256, Print::Neon), neon);
        let changed: Vec<usize> = (0..neon.len()).filter(|&i| neon[i] != gold[i]).collect();
        assert!(changed.len() > 8000, "{}", changed.len());
        assert!(changed.iter().all(|i| framed((i % 256) as f32 + 0.5, (i / 256) as f32 + 0.5)));
        // In no picture does the frame's place hold much more than the frame: 6 % or so.
        for id in 1..=55 {
            let part = ink(id).unwrap().iter().enumerate().filter(|&(i, &v)| v > 127 && framed((i % 256) as f32, (i / 256) as f32)).count() * 100 / (SIDE * SIDE);
            assert!((12..28).contains(&part), "{id}: {part}%");
        }
    }

    #[test]
    fn the_shares_of_a_pixel_make_a_whole() {
        for to in [1, 54, 100, 256, 300] {
            for (first, part) in shares(to) {
                assert!(first + part.len() <= SIDE);
                assert!((part.iter().sum::<f32>() - 1.0).abs() < 1e-3);
            }
        }
    }
}
