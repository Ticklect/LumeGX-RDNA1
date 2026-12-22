//! The popup of an achievement unlocked, as a console shows one: its picture leaps up at the
//! bottom of the game's image with a chime, a plate opens from behind it to both sides with what
//! was earned, stays a while, and closes again.
//!
//! No window of its own: the layer draws it over the frame it presents, so it shows in every
//! window mode and takes no focus from the game. What does not change is made once ([`Scene`]);
//! the frames are put together from it on the caller's thread, and the present only takes the
//! last one ready.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use larp_achievements::art::{self, Print};
use larp_achievements::{Grade, by_id};
use larp_core::i18n;
use larp_gpu::overlay::PopupAt;

use super::look::{Canvas, Font, Rgb};
use crate::chime;

/// What a popup says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    One(u32),
    /// So many at once; `from_save`: they were earned before achievements were kept here.
    Many { count: usize, from_save: bool },
}

impl Shown {
    /// What its frame is printed in: a gold or a platinum one's is its own.
    fn print(self) -> Print {
        match self {
            Shown::One(id) => match by_id(id).map(|a| a.grade) {
                Some(Grade::Platinum) => Print::Ice,
                Some(Grade::Gold) => Print::Gold,
                _ => Print::Neon,
            },
            Shown::Many { .. } => Print::Neon,
        }
    }

    /// Whether it is one of the few that are celebrated more.
    pub(crate) fn special(self) -> bool {
        self.print() != Print::Neon
    }
}

/// Where popups stand and how big they are: the player's choice, for the whole run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Style {
    at: PopupAt,
    size: f32,
}

impl Style {
    const ORIGINAL: Style = Style { at: PopupAt::Bottom, size: 0.77 };

    /// By the names of the variables; one not known is the original's.
    pub(crate) fn of(place: &str, size: &str) -> Style {
        Style {
            at: match place {
                "top" => PopupAt::Top,
                "top-left" => PopupAt::TopLeft,
                "top-right" => PopupAt::TopRight,
                "bottom-left" => PopupAt::BottomLeft,
                "bottom-right" => PopupAt::BottomRight,
                _ => PopupAt::Bottom,
            },
            size: match size {
                "small" => 0.64,
                "large" => 1.0,
                _ => Style::ORIGINAL.size,
            },
        }
    }

    /// Where the plate opens from: its left end stays (0), its middle, or its right end (1).
    fn anchor(self) -> f32 {
        match self.at {
            PopupAt::TopLeft | PopupAt::BottomLeft => 0.0,
            PopupAt::Bottom | PopupAt::Top => 0.5,
            PopupAt::TopRight | PopupAt::BottomRight => 1.0,
        }
    }
}

static STYLE: Mutex<Style> = Mutex::new(Style::ORIGINAL);

pub(crate) fn set_style(style: Style) {
    *held(&STYLE) = style;
}

/// The popup's texts and its picture.
#[derive(Debug, Clone)]
struct Card {
    over: String,
    name: String,
    about: String,
    /// The points, and the colour of their grade.
    points: Option<(u16, Rgb)>,
    picture: u32,
    print: Print,
}

impl Card {
    /// A gold or platinum one: a sound and colours of its own, the light goes over it twice, and
    /// more of the light behind the picture stays.
    fn special(&self) -> bool {
        self.print != Print::Neon
    }
}

fn card(shown: Shown) -> Card {
    let print = shown.print();
    let over = i18n::text(match print {
        Print::Neon => "achievements.unlocked",
        Print::Gold => "achievements.gold",
        Print::Ice => "achievements.platinum",
    });
    let plain = Card { over: over.to_uppercase(), name: String::new(), about: String::new(), points: None, picture: art::SEVERAL, print };
    match shown {
        Shown::One(id) => match by_id(id) {
            Some(a) => Card {
                name: a.name_in(i18n::language()).to_owned(),
                about: a.about.of(i18n::language()).to_owned(),
                points: (a.points > 0).then(|| (a.points, a.grade.colour())),
                picture: a.id,
                ..plain
            },
            // One the list does not know (a later version of the title's): its number.
            None => Card { name: i18n::format("achievements.number", &[&id]), ..plain },
        },
        Shown::Many { count, from_save } => Card {
            name: i18n::format("achievements.many", &[&count]),
            about: if from_save { i18n::text("achievements.from_save").to_owned() } else { String::new() },
            ..plain
        },
    }
}

// ---- the picture ----

/// Measures for an output 1080 pixels high.
const HIGH: f32 = 96.0;
/// Around the plate, for its shadow and the light of the picture; the same at every size.
const MARGIN: f32 = 48.0;
/// From the picture to the texts, and from what is last to the plate's end.
const PAD: f32 = 24.0;
/// The room the texts have at least and at most: the plate is as long as they need.
const ROOM: (f32, f32) = (230.0, 520.0);
/// The points' column.
const POINTS: f32 = 92.0;

const OVER: (&str, f32, i32) = ("Bahnschrift SemiBold", 15.0, 400);
const NAME: (&str, f32, i32) = ("Bahnschrift SemiBold Condensed", 34.0, 700);
const ABOUT: (&str, f32, i32) = ("Bahnschrift SemiCondensed", 18.0, 400);
const NUMBER: (&str, f32, i32) = ("Bahnschrift SemiBold Condensed", 38.0, 700);
const G: (&str, f32, i32) = ("Bahnschrift SemiBold", 17.0, 400);

const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const SOFT: Rgb = (0xCB, 0xC1, 0xDA);
/// The small line over the name goes from one to the other.
const WARM: (Rgb, Rgb) = ((0xFF, 0xA0, 0x6E), (0xFF, 0x62, 0xBC));
/// The same on a gold and on a platinum one.
const GOLDEN: (Rgb, Rgb) = ((0xFF, 0xE3, 0x8F), (0xF4, 0xAE, 0x3A));
const ICY: (Rgb, Rgb) = ((0xE6, 0xFA, 0xFF), (0x8C, 0xCB, 0xFF));
/// The light that goes over all, by the print.
const SHEEN: [f32; 3] = [255.0, 236.0, 250.0];
const GOLD_SHEEN: [f32; 3] = [255.0, 226.0, 140.0];
const ICE_SHEEN: [f32; 3] = [214.0, 244.0, 255.0];
/// The plate, top and bottom.
const PLATE: (Rgb, Rgb) = ((0x22, 0x10, 0x3C), (0x12, 0x08, 0x22));
const PLATE_SOLID: f32 = 0.95;
/// The light of the picture's frame on the plate right beside it.
const SPILL: f32 = 0.30;

/// Letters as how much of each pixel they cover, `w` wide.
struct Mask {
    w: usize,
    cover: Vec<u8>,
    /// How far in the text begins: some letters lean out of their own width.
    lean: usize,
}

/// GDI's own smoothing is coarse, and off for some faces at small sizes: the letters are drawn
/// so many times larger and brought down.
const FINE: u32 = 4;

/// `text` as a mask, its line's middle at half the mask's height; `apart`: added between
/// letters, in hundredths of the size.
fn letters(text: &str, (face, size, weight): (&'static str, f32, i32), apart: f32, chinese: bool) -> Option<Mask> {
    let big = (size * FINE as f32).round().max(1.0);
    let font: Font = (face, big as u32, weight);
    let apart = (big * apart / 100.0).round();
    let mut ruler = Canvas::new(1, 1, chinese)?;
    let long: f32 = if apart > 0.0 { text.chars().map(|c| ruler.width(c.encode_utf8(&mut [0; 4]), font) + apart).sum() } else { ruler.width(text, font) };
    let in_by = (size * 0.12).ceil();
    let lean = FINE as f32 * in_by;
    let w = ((long + 2.0 * lean) as u32).div_ceil(FINE).max(1);
    let h = (size * 1.6).ceil() as u32;
    let mut c = Canvas::new(w * FINE, h * FINE, chinese)?;
    let mid = (h * FINE) as f32 / 2.0;
    if apart > 0.0 {
        let mut x = lean;
        for letter in text.chars() {
            let letter = letter.encode_utf8(&mut [0; 4]).to_owned();
            c.text(x, mid, &letter, font, WHITE);
            x += ruler.width(&letter, font) + apart;
        }
    } else {
        c.text(lean, mid, text, font, WHITE);
    }
    let px = c.px();
    let (fine, wide) = (FINE as usize, (w * FINE) as usize);
    let cover = (0..(w * h) as usize)
        .map(|i| {
            let (x, y) = (i % w as usize * fine, i / w as usize * fine);
            let sum: u32 = (0..fine * fine).map(|j| u32::from(px[((y + j / fine) * wide + x + j % fine) * 4])).sum();
            (sum / (FINE * FINE)) as u8
        })
        .collect();
    Some(Mask { w: w as usize, cover, lean: in_by as usize })
}

/// How wide `text` is, in pixels.
fn width(text: &str, (face, size, weight): (&'static str, f32, i32), chinese: bool) -> f32 {
    let font = (face, (size * FINE as f32).round().max(1.0) as u32, weight);
    Canvas::new(1, 1, chinese).map_or(0.0, |mut c| c.width(text, font) / FINE as f32)
}

/// `text` cut with "…" to fit `room`.
fn fitted(text: &str, font: (&'static str, f32, i32), room: f32, chinese: bool) -> String {
    let big = (font.0, (font.1 * FINE as f32).round().max(1.0) as u32, font.2);
    Canvas::new(1, 1, chinese).map_or_else(String::new, |mut c| c.fitted(text, big, room * FINE as f32))
}

/// A line of text on the plate.
struct Line {
    mask: Mask,
    /// Its left end from the plate's, and its middle from the plate's top.
    x: f32,
    mid: f32,
    /// Its colour at its two ends.
    colour: (Rgb, Rgb),
    /// When it comes in.
    from: f32,
}

/// All a popup's frames are made of, for one output.
struct Scene {
    output: (u32, u32),
    style: Style,
    /// Pixels to a measure.
    k: f32,
    /// The picture's size: the plate and its margin.
    size: (usize, usize),
    margin: usize,
    /// The plate's height (and the achievement's picture's side), and its length when open.
    high: usize,
    long: usize,
    tile: Vec<[u8; 3]>,
    lines: Vec<Line>,
    /// Where the line before the points stands.
    rule: Option<usize>,
    print: Print,
    /// How much of the light behind the picture stays.
    glow: f32,
    /// How much of the picture's light falls on the plate, by the way from it.
    spill: Vec<f32>,
}

// ---- the times, in seconds ----

/// The picture leaps up, the plate opens behind it, the texts follow, and a light goes over all.
const LEAP: f32 = 0.42;
const OPEN: (f32, f32) = (0.36, 0.98);
const TEXTS: f32 = 0.62;
const SHINE: (f32, f32) = (1.10, 1.85);
/// The second time, on a special one.
const AGAIN: (f32, f32) = (2.10, 2.95);
/// From here on it stands still.
const STILL: f32 = 1.9;
const SPECIAL_STILL: f32 = 3.0;
/// How long it takes to close.
const CLOSE: f32 = 0.62;

/// How far a time is into a span, 0 to 1.
fn through(t: f32, from: f32, to: f32) -> f32 {
    ((t - from) / (to - from)).clamp(0.0, 1.0)
}
/// Quick at first, then coming to rest; and its reverse.
fn settle(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(4)
}
fn leave(t: f32) -> f32 {
    t * t * t
}
/// Past its end and back to it.
fn spring(t: f32) -> f32 {
    let u = t - 1.0;
    1.0 + 2.6 * u * u * u + 1.6 * u * u
}

/// What a moment looks like.
#[derive(Debug, Clone, Copy)]
struct Pose {
    /// The picture's size and how solid it is.
    scale: f32,
    solid: f32,
    /// How far the plate is open.
    open: f32,
    /// The time the texts go by, and how solid they are.
    text: f32,
    words: f32,
    /// The light behind the picture (what stays of it, and its burst), the flash on it, and
    /// where the light over all is.
    glow: f32,
    burst: f32,
    flash: f32,
    shine: Option<f32>,
}

impl Pose {
    fn coming(t: f32) -> Pose {
        let burst = through(t, 0.05, 0.22) * (1.0 - through(t, 0.22, 1.25)).powi(2);
        Pose {
            scale: 0.25 + 0.75 * spring(through(t, 0.0, LEAP)),
            solid: through(t, 0.0, 0.1),
            open: settle(through(t, OPEN.0, OPEN.1)),
            text: t,
            words: 1.0,
            glow: through(t, 0.0, 0.3),
            burst,
            flash: 0.85 * (1.0 - through(t, 0.02, 0.4)).powi(2),
            // Past `STILL` there is only a special one.
            shine: [SHINE, AGAIN].into_iter().find(|s| t > s.0 && t < s.1).map(|s| through(t, s.0, s.1)),
        }
    }

    /// `t` since it began to close.
    fn going(t: f32) -> Pose {
        let gone = leave(through(t, 0.36, CLOSE));
        Pose {
            scale: 1.0 - 0.75 * gone,
            solid: 1.0 - gone,
            open: 1.0 - settle(through(t, 0.08, 0.42)),
            text: STILL,
            words: 1.0 - through(t, 0.0, 0.14),
            glow: 1.0 - gone,
            burst: 0.0,
            flash: 0.0,
            shine: None,
        }
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> [f32; 3] {
    [mix(f32::from(a.0), f32::from(b.0), t), mix(f32::from(a.1), f32::from(b.1), t), mix(f32::from(a.2), f32::from(b.2), t)]
}

/// Lays `colour` over a pixel (premultiplied).
fn lay(p: &mut [f32; 4], colour: [f32; 3], solid: f32) {
    let rest = 1.0 - solid;
    for (c, new) in p.iter_mut().zip(colour) {
        *c = *c * rest + new * solid;
    }
    p[3] = p[3] * rest + solid;
}

impl Scene {
    /// From when on it stands still.
    fn still(&self) -> f32 {
        if self.print == Print::Neon { STILL } else { SPECIAL_STILL }
    }

    /// None on an output too small for it to be read.
    fn new(card: &Card, output: (u32, u32), style: Style, chinese: bool) -> Option<Scene> {
        let k = output.1 as f32 / 1080.0 * style.size;
        let margin = (MARGIN * output.1 as f32 / 1080.0).round();
        let s = |v: f32| (v * k).round();
        let sized = |f: (&'static str, f32, i32)| (f.0, (f.1 * k).max(8.0), f.2);
        let high = s(HIGH) as usize;
        if high < 32 {
            return None;
        }
        // The caps of the line over the name stand apart, but for scripts whose letters join.
        let apart = if chinese { 0.0 } else { 9.0 };
        let (over, name, about) = (sized(OVER), sized(NAME), sized(ABOUT));
        let points = if card.points.is_some() { s(POINTS) } else { 0.0 };
        let fixed = high as f32 + s(PAD) + points + if card.points.is_some() { s(8.0) } else { s(PAD + 6.0) };
        let most = (ROOM.1 * k).min(output.0 as f32 - 2.0 * margin - fixed);
        if most < ROOM.0 * k {
            return None;
        }
        let line = letters(&card.over, over, apart, chinese)?;
        let (named, told) = (fitted(&card.name, name, most, chinese), fitted(&card.about, about, most, chinese));
        let need = width(&named, name, chinese).max(width(&told, about, chinese)).max((line.w - line.lean) as f32);
        let room = need.clamp(ROOM.0 * k, most).ceil();
        let long = (fixed + room) as usize;

        let x = high as f32 + s(PAD);
        let mids = if card.about.is_empty() { [31.0, 60.0, 0.0] } else { [22.0, 48.0, 76.0] };
        let warm = match card.print {
            Print::Neon => WARM,
            Print::Gold => GOLDEN,
            Print::Ice => ICY,
        };
        let mut lines = vec![
            Line { mask: line, x, mid: mids[0] * k, colour: warm, from: TEXTS },
            Line { mask: letters(&named, name, 0.0, chinese)?, x, mid: mids[1] * k, colour: (WHITE, WHITE), from: TEXTS + 0.07 },
        ];
        if !told.is_empty() {
            lines.push(Line { mask: letters(&told, about, 0.0, chinese)?, x, mid: mids[2] * k, colour: (SOFT, SOFT), from: TEXTS + 0.14 });
        }
        let mut rule = None;
        if let Some((n, colour)) = card.points {
            let (number, g) = (n.to_string(), sized(G));
            let big = sized(NUMBER);
            let (a, gap, b) = (width(&number, big, chinese), s(4.0), width("G", g, chinese));
            let start = long as f32 - points + (points - a - gap - b) / 2.0;
            let mid = HIGH * k * 0.5;
            lines.push(Line { mask: letters(&number, big, 0.0, chinese)?, x: start, mid, colour: (colour, colour), from: TEXTS + 0.2 });
            // On the number's baseline.
            lines.push(Line { mask: letters("G", g, 0.0, chinese)?, x: start + a + gap, mid: mid + (big.1 - g.1) * 0.36, colour: (colour, colour), from: TEXTS + 0.2 });
            rule = Some((long as f32 - points) as usize);
        }
        let margin = margin as usize;
        Some(Scene {
            output,
            style,
            k,
            size: (long + 2 * margin, high + 2 * margin),
            margin,
            high,
            long,
            tile: art::picture_in(card.picture, high as u32, card.print),
            print: card.print,
            lines,
            rule,
            glow: if card.special() { 0.6 } else { 0.18 },
            spill: (0..long).map(|x| SPILL * (-((x as f32 - high as f32).max(0.0)) / (1.5 * high as f32)).exp()).collect(),
        })
    }

    /// The picture of a moment: RGBA rows.
    fn frame(&self, pose: Pose) -> Vec<[u8; 4]> {
        let (w, h) = self.size;
        let (margin, high) = (self.margin as f32, self.high as f32);
        let mut px = vec![[0f32; 4]; w * h];
        // The plate grows out of the middle, or from the output's edge it stands at; the picture
        // rides on its left end.
        let now = mix(high, self.long as f32, pose.open).round();
        let left = (margin + (self.long as f32 - now) * self.style.anchor()).round();
        let (top, bottom, right) = (margin, margin + high, left + now);
        // Tile's middle.
        let (cx, cy) = (left + high / 2.0, margin + high / 2.0);

        // Its shadow, and the light of the picture's own colours behind it.
        let reach = margin * 0.92;
        let glow = (self.glow * pose.glow + (1.0 - self.glow) * pose.burst) * pose.solid;
        let step = (4.0 * self.k).round().max(1.0);
        for (y, row) in px.chunks_exact_mut(w).enumerate() {
            let py = y as f32 + 0.5;
            let dy = (top + 4.0 * self.k - py).max(py - bottom - 4.0 * self.k).max(0.0);
            let ly = ((py - cy).abs() - high * 0.32).max(0.0);
            let light = self.print.colour((py - top) / high).map(f32::from);
            for (x, p) in row.iter_mut().enumerate() {
                let at = x as f32 + 0.5;
                if py > top && py < bottom && at > left + high && at < right - 2.0 * step {
                    continue;
                }
                let dx = (left - at).max(at - right).max(0.0);
                let far = 1.0 - ((dx * dx + dy * dy).sqrt() / reach).min(1.0);
                if far > 0.0 {
                    lay(p, [6.0, 2.0, 14.0], 0.55 * far * far * far * pose.solid);
                }
                let lx = ((at - cx).abs() - high * 0.32).max(0.0);
                let near = 1.0 - ((lx * lx + ly * ly).sqrt() / (margin + high * 0.16)).min(1.0);
                if near > 0.0 && glow > 0.0 {
                    lay(p, light, (0.95 * near * near * glow).min(1.0));
                }
            }
        }

        // The plate, its free corners stepped as the picture's frame is.
        let (from, to) = (left as usize, right as usize);
        if pose.open > 0.0 {
            let strip = (4.0 * self.k).round().max(2.0);
            for y in 0..self.high {
                let fy = y as f32;
                let inset = [fy, high - 1.0 - fy].map(|d| if d < step { 2.0f32 } else if d < 2.0 * step { 1.0 } else { 0.0 });
                let end = to - (inset[0].max(inset[1]) * step) as usize;
                let ground = mix_rgb(PLATE.0, PLATE.1, fy / high);
                let light = self.print.colour(0.12 + 0.76 * fy / high).map(f32::from);
                let row = &mut px[(y + self.margin) * w..][..w];
                for (x, p) in row[..end.max(from)].iter_mut().enumerate().skip(from) {
                    let spill = self.spill[(x - from).min(self.long - 1)];
                    lay(p, std::array::from_fn(|c| mix(ground[c], light[c], spill)), PLATE_SOLID);
                    // Along the foot, the colours of the picture's frame from its own on.
                    if fy >= high - strip {
                        lay(p, self.print.colour(1.0 - (x as f32 - left) / now).map(f32::from), 1.0);
                    }
                }
            }
            if let Some(rule) = self.rule {
                let (x, seen) = (from + rule, 0.16 * pose.words * through(pose.text, TEXTS + 0.2, TEXTS + 0.45));
                let wide = (1.2 * self.k).round().max(1.0) as usize;
                if x + wide < to {
                    for y in (self.high * 24 / 100)..(self.high * 76 / 100) {
                        for p in &mut px[(y + self.margin) * w + x..][..wide] {
                            lay(p, [255.0; 3], seen);
                        }
                    }
                }
            }
            for line in &self.lines {
                self.write(&mut px, line, pose, left, right);
            }
        }

        self.stamp(&mut px, (cx, cy), pose);

        // The light that goes over all, slanted.
        if let Some(at) = pose.shine {
            let wide = 46.0 * self.k;
            let (sheen, strong) = match self.print {
                Print::Neon => (SHEEN, 0.30),
                Print::Gold => (GOLD_SHEEN, 0.46),
                Print::Ice => (ICE_SHEEN, 0.46),
            };
            let middle = mix(left - wide, right + high * 0.5 + wide, at);
            for y in 0..self.high {
                let slant = middle - (y as f32) * 0.45;
                let (a, b) = ((slant - wide).max(left) as usize, (slant + wide).clamp(left, right) as usize);
                for (x, p) in px[(y + self.margin) * w..][..w].iter_mut().enumerate().take(b).skip(a) {
                    let d = 1.0 - ((x as f32 - slant) / wide).abs().min(1.0);
                    if p[3] > 0.9 {
                        lay(p, sheen, strong * d * d);
                    }
                }
            }
        }

        px.into_iter()
            .map(|[r, g, b, a]| {
                if a <= 0.002 {
                    return [0; 4];
                }
                [r / a, g / a, b / a, a * 255.0].map(|v| v.round().clamp(0.0, 255.0) as u8)
            })
            .collect()
    }

    /// A line of text: it slides in from the left as it appears, inside the plate.
    fn write(&self, px: &mut [[f32; 4]], line: &Line, pose: Pose, left: f32, right: f32) {
        let come = settle(through(pose.text, line.from, line.from + 0.38));
        let solid = pose.words * through(pose.text, line.from, line.from + 0.24);
        if solid <= 0.0 {
            return;
        }
        let (w, tall) = (self.size.0, line.mask.cover.len() / line.mask.w);
        let x0 = (left + line.x - 16.0 * self.k * (1.0 - come)).round() as isize - line.mask.lean as isize;
        let y0 = (self.margin as f32 + line.mid - tall as f32 / 2.0).round() as isize;
        let edge = (right - 4.0 * self.k) as isize;
        for (y, row) in line.mask.cover.chunks_exact(line.mask.w).enumerate() {
            let y = y0 + y as isize;
            if y < 0 || y as usize >= self.size.1 {
                continue;
            }
            for (x, &cover) in row.iter().enumerate().filter(|(_, c)| **c > 0) {
                let at = x0 + x as isize;
                if at < left as isize || at >= edge {
                    continue;
                }
                let colour = mix_rgb(line.colour.0, line.colour.1, x as f32 / line.mask.w as f32);
                lay(&mut px[y as usize * w + at as usize], colour, f32::from(cover) / 255.0 * solid);
            }
        }
    }

    /// The achievement's picture, its middle at `at`.
    fn stamp(&self, px: &mut [[f32; 4]], at: (f32, f32), pose: Pose) {
        let (w, h) = self.size;
        let side = self.high as f32 * pose.scale;
        if side < 1.0 || pose.solid <= 0.0 {
            return;
        }
        let (x0, y0) = (at.0 - side / 2.0, at.1 - side / 2.0);
        let (n, still) = (self.high, (pose.scale - 1.0).abs() < 1e-3);
        let cover = |p: f32, from: f32| ((p + 1.0).min(from + side) - p.max(from)).clamp(0.0, 1.0);
        for y in (y0.floor().max(0.0) as usize)..((y0 + side).ceil() as usize).min(h) {
            for x in (x0.floor().max(0.0) as usize)..((x0 + side).ceil() as usize).min(w) {
                let edge = cover(x as f32, x0) * cover(y as f32, y0);
                let (u, v) = ((x as f32 + 0.5 - x0) / pose.scale - 0.5, (y as f32 + 0.5 - y0) / pose.scale - 0.5);
                let (u, v) = (u.clamp(0.0, (n - 1) as f32), v.clamp(0.0, (n - 1) as f32));
                let mut c = if still {
                    self.tile[v.round() as usize * n + u.round() as usize].map(f32::from)
                } else {
                    let (i, j) = (u as usize, v as usize);
                    let (i1, j1) = ((i + 1).min(n - 1), (j + 1).min(n - 1));
                    let (fu, fv) = (u - i as f32, v - j as f32);
                    let t = |x: usize, y: usize, c: usize| f32::from(self.tile[y * n + x][c]);
                    std::array::from_fn(|c| mix(mix(t(i, j, c), t(i1, j, c), fu), mix(t(i, j1, c), t(i1, j1, c), fu), fv))
                };
                for v in &mut c {
                    *v = mix(*v, 255.0, pose.flash);
                }
                lay(&mut px[y * w + x], c, edge * pose.solid);
            }
        }
    }
}

// ---- on the screen ----

/// The popup there is: what is drawn for it now, and what its frames are made of.
struct Stage {
    card: Card,
    scene: Arc<Scene>,
}
static STAGE: Mutex<Option<Stage>> = Mutex::new(None);
/// The output the last present was for.
static OUTPUT: Mutex<Option<(u32, u32)>> = Mutex::new(None);

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often a frame is made while it moves.
const TICK: Duration = Duration::from_micros(16_667);

fn chinese() -> bool {
    i18n::language().starts_with("zh")
}

/// Hands a frame to the next present. Should the output have changed since, that present makes
/// the popup anew for it, standing still.
fn hand(card: &Card, scene: &Arc<Scene>, pose: Pose) {
    let (frame, scene, card) = (scene.frame(pose), scene.clone(), card.clone());
    larp_gpu::overlay::show_popup(scene.style.at, Arc::new(move |w, h| {
        if (w, h) == scene.output {
            return Some((scene.size.0 as u32, scene.size.1 as u32, frame.clone()));
        }
        let other = Scene::new(&card, (w, h), scene.style, chinese())?;
        Some((other.size.0 as u32, other.size.1 as u32, other.frame(Pose::coming(other.still()))))
    }));
}

/// The frames of `pose` from 0 to `long` seconds, in time.
fn play(card: &Card, scene: &Arc<Scene>, long: f32, pose: impl Fn(f32) -> Pose) {
    let start = Instant::now();
    loop {
        let t = start.elapsed();
        hand(card, scene, pose(t.as_secs_f32().min(long)));
        if t.as_secs_f32() >= long {
            return;
        }
        // On the beat: a frame that took long does not put off the ones after it.
        let next = TICK * (t.as_nanos() / TICK.as_nanos() + 1) as u32;
        std::thread::sleep(next.saturating_sub(start.elapsed()));
    }
}

/// The output the game presents to now; none if it presents nothing for `wait`.
fn output(wait: Duration) -> Option<(u32, u32)> {
    *held(&OUTPUT) = None;
    larp_gpu::overlay::show_popup(PopupAt::Bottom, Arc::new(|w, h| {
        *held(&OUTPUT) = Some((w, h));
        // Nothing to be seen, in place of the last frame of the popup before.
        Some((1, 1, vec![[0; 4]]))
    }));
    let start = Instant::now();
    while start.elapsed() < wait {
        if let Some(found) = *held(&OUTPUT) {
            return Some(found);
        }
        std::thread::sleep(TICK);
    }
    larp_gpu::overlay::hide_popup();
    None
}

/// Shows the popup of `shown`, with its chime if `sound`; the caller's thread draws it until it
/// stands. False if the game presents nothing now (it loads, or is minimized): to be asked again.
pub(crate) fn show(shown: Shown, sound: bool) -> bool {
    hide();
    let Some(output) = output(Duration::from_secs(2)) else { return false };
    let card = card(shown);
    let Some(scene) = Scene::new(&card, output, *held(&STYLE), chinese()).map(Arc::new) else {
        larp_gpu::overlay::hide_popup();
        return true;
    };
    if sound {
        chime::play(card.special());
    }
    play(&card, &scene, scene.still(), Pose::coming);
    *held(&STAGE) = Some(Stage { card, scene });
    true
}

/// Closes the popup, if there is one.
pub(crate) fn hide() {
    let Some(Stage { card, scene }) = held(&STAGE).take() else { return };
    play(&card, &scene, CLOSE, Pose::going);
    larp_gpu::overlay::hide_popup();
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUTS: [(u32, u32); 5] = [(1280, 720), (1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)];

    const STYLE: Style = Style::ORIGINAL;

    fn solid(p: &[[u8; 4]]) -> usize {
        p.iter().filter(|p| p[3] > 200).count()
    }

    #[test]
    fn a_popup_is_made_for_every_common_output() {
        for output in OUTPUTS {
            for shown in [Shown::One(1), Shown::One(55), Shown::One(900), Shown::Many { count: 9, from_save: true }] {
                let scene = Scene::new(&card(shown), output, STYLE, false).expect("made");
                let frame = scene.frame(Pose::coming(STILL));
                assert_eq!(frame.len(), scene.size.0 * scene.size.1);
                assert!(scene.size.0 < output.0 as usize * 6 / 10 && scene.size.1 < output.1 as usize / 5, "{output:?}: {:?}", scene.size);
                assert_eq!(frame[0][3], 0, "nothing in the corner");
                assert!(frame[scene.size.1 / 2 * scene.size.0 + scene.size.0 / 2][3] >= 240, "the plate");
            }
        }
        assert!(Scene::new(&card(Shown::One(1)), (320, 180), STYLE, false).is_none());
    }

    #[test]
    fn it_grows_stands_and_goes() {
        let scene = Scene::new(&card(Shown::One(1)), (1920, 1080), STYLE, false).unwrap();
        let at = |t: f32| solid(&scene.frame(Pose::coming(t)));
        assert_eq!(solid(&scene.frame(Pose::coming(0.0))), 0);
        let sizes = [0.2, 0.5, 0.7, STILL].map(at);
        assert!(sizes.is_sorted() && sizes[0] > 1800 && sizes[3] > 24_000, "{sizes:?}");
        // The close begins where the opening ended, and ends with nothing.
        assert_eq!(scene.frame(Pose::going(0.0)), scene.frame(Pose::coming(STILL)));
        assert!(scene.frame(Pose::going(CLOSE)).iter().all(|p| p[3] == 0));
    }

    #[test]
    fn it_opens_from_the_edge_it_stands_at() {
        let card = card(Shown::One(1));
        // The columns the picture covers as it has leapt, and the whole popup at the end.
        let span = |place: &str, t: f32| {
            let s = Scene::new(&card, (1920, 1080), Style::of(place, "medium"), false).unwrap();
            let f = s.frame(Pose::coming(t));
            let row = &f[(s.margin + s.high / 2) * s.size.0..][..s.size.0];
            (row.iter().position(|p| p[3] > 230).unwrap(), s.size.0 - row.iter().rposition(|p| p[3] > 230).unwrap() - 1)
        };
        for place in ["bottom", "top", "top-left", "top-right", "bottom-left", "bottom-right"] {
            assert_eq!(span(place, STILL), (48, 48), "{place}");
            let (left, right) = span(place, 0.36);
            let from = if left.abs_diff(right) < 4 { "middle" } else if left < right { "left" } else { "right" };
            let end = place.rsplit('-').next().unwrap();
            assert_eq!(from, if place.contains('-') { end } else { "middle" }, "{place}: {left} {right}");
        }
        assert_eq!(Style::of("", ""), Style::ORIGINAL);
    }

    #[test]
    fn it_covers_nothing_of_the_title_s() {
        // On an output 1920 x 1080, from pictures of the game: left, top, right, bottom.
        let own = [
            ("compass", [600, 0, 1320, 80]),
            ("health", [0, 0, 220, 60]),
            ("money", [1740, 0, 1920, 100]),
            ("map", [0, 868, 350, 1080]),
            ("subtitles", [560, 990, 1360, 1080]),
            ("buttons", [1640, 965, 1920, 1080]),
        ];
        for place in ["bottom", "top", "top-left", "top-right", "bottom-left", "bottom-right"] {
            for size in ["small", "medium", "large"] {
                let style = Style::of(place, size);
                for shown in [Shown::One(11), Shown::One(13)] {
                    let s = Scene::new(&card(shown), (1920, 1080), style, false).unwrap();
                    let (x, y) = larp_gpu::overlay::popup_corner(style.at, (1920, 1080), (s.size.0 as u32, s.size.1 as u32));
                    let (left, top) = (x as usize + s.margin, y as usize + s.margin);
                    let (right, bottom) = (left + s.long, top + s.high);
                    assert!(right <= 1920 - 40 && left >= 40, "{place} {size}: {left} to {right}");
                    for (what, [l, t, r, b]) in own {
                        assert!(right <= l || left >= r || bottom <= t || top >= b, "{place} {size} covers the {what}: {left},{top} {right},{bottom}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_size_is_made_and_fits() {
        for output in OUTPUTS {
            let high = ["small", "medium", "large"].map(|size| {
                let s = Scene::new(&card(Shown::One(11)), output, Style::of("top-left", size), false).expect("made");
                assert!(s.size.0 < output.0 as usize * 7 / 10 && s.size.1 < output.1 as usize / 4, "{output:?} {size}: {:?}", s.size);
                s.high
            });
            assert!(high.is_sorted() && high[0] * 3 / 2 <= high[2], "{high:?}");
        }
    }

    #[test]
    fn letters_have_smooth_edges() {
        // Of a line's pixels that are touched, many are covered in part, in many degrees.
        for font in [OVER, NAME, ABOUT] {
            let m = letters("Conquista", font, 0.0, false).unwrap();
            let part: std::collections::BTreeSet<u8> = m.cover.iter().copied().filter(|&c| c > 0 && c < 255).collect();
            assert!(part.len() > 60, "{font:?}: {} degrees", part.len());
        }
    }

    #[test]
    fn one_the_list_does_not_know_is_shown_by_its_number() {
        assert!(card(Shown::One(900)).name.contains("900"));
        assert!(card(Shown::Many { count: 9, from_save: true }).name.contains('9'));
    }

    #[test]
    fn gold_and_platinum_have_a_popup_of_their_own() {
        assert_eq!([1, 13, 55, 900].map(|id| card(Shown::One(id)).print), [Print::Neon, Print::Gold, Print::Ice, Print::Neon]);
        assert!(!Shown::Many { count: 9, from_save: false }.special());
        let [common, gold, platinum] = [1, 13, 55].map(|id| card(Shown::One(id)).over);
        assert!(common != gold && gold != platinum);
        // The light goes over it a second time, and it is still after that as any other.
        let scene = Scene::new(&card(Shown::One(13)), (1920, 1080), STYLE, false).unwrap();
        let still = scene.frame(Pose::coming(scene.still()));
        assert_ne!(scene.frame(Pose::coming(2.5)), still);
        assert_eq!(scene.frame(Pose::coming(STILL)), still);
        assert_eq!(scene.frame(Pose::going(0.0)), still);
    }

    /// Nothing is cut short, in any language the list has.
    #[test]
    fn every_text_fits_its_line() {
        // At every size, on the outputs the game presents to: small letters are not always as
        // narrow as they are small.
        for k in ["small", "medium", "large"].into_iter().flat_map(|size| [1.0, 2.0].map(|k| k * Style::of("", size).size)) {
            let sized = |f: (&'static str, f32, i32)| (f.0, (f.1 * k).max(8.0), f.2);
            for a in larp_achievements::LIST {
                for text in [a.about.en, a.about.pt, a.about.es] {
                    assert_eq!(fitted(text, sized(ABOUT), ROOM.1 * k, false), text, "{k}");
                }
                for name in [a.name, a.name_pt] {
                    assert_eq!(fitted(name, sized(NAME), ROOM.1 * k, false), name, "{k}");
                }
            }
        }
    }

    /// Writes popups to be looked at as raw RGBA frames, one file a popup: some moments of each,
    /// or with `LARP_POPUP_MOVIE=1` the three kinds in the three sizes, all that moves of them,
    /// 60 a second (`LARP_POPUP_MOVIE=2160,top-right,large`: for that height, place and size). How long a frame takes is only true of a release build:
    /// `LARP_LANGUAGE=pt-BR LARP_POPUP_OUT=<folder> cargo test -p larp-hle popup -- --ignored --nocapture`.
    #[test]
    #[ignore = "writes pictures"]
    fn pictures() {
        let out = std::path::PathBuf::from(std::env::var_os("LARP_POPUP_OUT").expect("LARP_POPUP_OUT"));
        let asked = std::env::var("LARP_POPUP_MOVIE").unwrap_or_default();
        let movie = !asked.is_empty();
        let mut asked = asked.split(',');
        let high: u32 = asked.next().and_then(|h| h.parse().ok()).filter(|&h| h >= 720).unwrap_or(1080);
        let (place, only) = (asked.next().unwrap_or_default(), asked.next());
        i18n::initialize(None);
        let kinds = [("story", Shown::One(1), high), ("gold", Shown::One(13), high), ("platinum", Shown::One(55), high)];
        let others = [("long", Shown::One(11), 1080u32), ("small", Shown::One(38), 720), ("big", Shown::One(8), 2160), ("many", Shown::Many { count: 9, from_save: true }, 1080)];
        let list: Vec<_> = if movie {
            kinds.into_iter().flat_map(|k| ["small", "medium", "large"].map(|size| (k, size))).filter(|(_, size)| only.is_none_or(|o| o == *size)).collect()
        } else {
            kinds.into_iter().chain(others).map(|k| (k, "medium")).collect()
        };
        std::thread::scope(|threads| {
            for ((name, shown, h), size) in list {
                let out = &out;
                threads.spawn(move || {
                    let began = Instant::now();
                    let scene = Scene::new(&card(shown), (h * 16 / 9, h), Style::of(place, size), false).unwrap();
                    let made = began.elapsed();
                    let poses: Vec<Pose> = if movie {
                        let all = |long: f32| (0..=(long * 60.0).round() as usize).map(|n| n as f32 / 60.0);
                        all(scene.still()).map(Pose::coming).chain(all(CLOSE).map(Pose::going)).collect()
                    } else {
                        let coming = [0.06, 0.16, 0.30, 0.46, 0.60, 0.76, 0.95, 1.45, 2.5].map(|t: f32| Pose::coming(t.min(scene.still())));
                        coming.into_iter().chain([0.10, 0.24, 0.46].map(Pose::going)).collect()
                    };
                    let began = Instant::now();
                    let frames: Vec<_> = poses.iter().map(|&pose| scene.frame(pose)).collect();
                    let each = began.elapsed() / poses.len() as u32;
                    println!("{name}-{size} {}x{} frames {} high {} long {} made {made:?} frame {each:?}", scene.size.0, scene.size.1, poses.len(), scene.high, scene.long);
                    let bytes: Vec<u8> = frames.iter().flatten().flatten().copied().collect();
                    std::fs::write(out.join(format!("{name}-{size}.rgba")), bytes).unwrap();
                });
            }
        });
    }
}
