// The launcher's own icons: one line set, drawn as vectors on a 24-unit grid with round ends,
// in place of Windows' Segoe icon font (whose glyphs mix weights and styles). Each is looked
// up by the Segoe code point the code already names, so a glyph not drawn here still shows
// from the font.

/// One stroke of an icon, in grid units (0..24, centre 12,12).
enum Ink {
    /// A polyline; `true` closes it.
    InkLine(&'static [(f32, f32)], bool),
    /// A circle's outline: centre and radius.
    InkRing(f32, f32, f32),
    /// A filled dot: centre and radius.
    InkDot(f32, f32, f32),
    /// A rounded rectangle's outline: left, top, width, height, corner radius.
    InkBox(f32, f32, f32, f32, f32),
    /// An arc: centre, radius, from and to angles in degrees (clockwise, 0 = right).
    InkArc(f32, f32, f32, f32, f32),
}
use Ink::{InkArc, InkBox, InkDot, InkLine, InkRing};

fn icon_ink(glyph: char) -> Option<&'static [Ink]> {
    Some(match glyph {
        // Chevrons, arrows, window buttons.
        '\u{e70d}' => &[InkLine(&[(6., 9.5), (12., 15.5), (18., 9.5)], false)],
        '\u{e76c}' => &[InkLine(&[(9.5, 6.), (15.5, 12.), (9.5, 18.)], false)],
        '\u{e72a}' => &[InkLine(&[(4.5, 12.), (19., 12.)], false), InkLine(&[(13., 6.), (19., 12.), (13., 18.)], false)],
        '\u{e74a}' => &[
            InkLine(&[(8., 20.), (8., 4.5)], false),
            InkLine(&[(4., 8.5), (8., 4.5), (12., 8.5)], false),
            InkLine(&[(16., 4.), (16., 19.5)], false),
            InkLine(&[(12., 15.5), (16., 19.5), (20., 15.5)], false),
        ],
        '\u{e73e}' => &[InkLine(&[(5., 12.5), (10., 17.5), (19., 7.)], false)],
        '\u{e8bb}' => &[InkLine(&[(6.5, 6.5), (17.5, 17.5)], false), InkLine(&[(17.5, 6.5), (6.5, 17.5)], false)],
        '\u{e921}' => &[InkLine(&[(6., 12.), (18., 12.)], false)],
        '\u{e922}' => &[InkBox(6., 6., 12., 12., 2.)],
        '\u{e923}' => &[InkBox(5., 9., 10., 10., 2.), InkLine(&[(9., 6.5), (9.5, 5.), (19., 5.), (19., 14.5), (17.5, 15.)], false)],
        // Light, settings, search, refresh.
        '\u{e706}' => &[
            InkRing(12., 12., 4.),
            InkLine(&[(12., 2.5), (12., 4.5)], false),
            InkLine(&[(12., 19.5), (12., 21.5)], false),
            InkLine(&[(2.5, 12.), (4.5, 12.)], false),
            InkLine(&[(19.5, 12.), (21.5, 12.)], false),
            InkLine(&[(5.3, 5.3), (6.7, 6.7)], false),
            InkLine(&[(17.3, 17.3), (18.7, 18.7)], false),
            InkLine(&[(5.3, 18.7), (6.7, 17.3)], false),
            InkLine(&[(17.3, 6.7), (18.7, 5.3)], false),
        ],
        '\u{e708}' => &[InkArc(12., 12., 8.5, -40., 220.), InkArc(12., 2.5, 8., 141., 39.)],
        '\u{e713}' => &[
            InkRing(12., 12., 3.),
            InkLine(
                &[
                    (10.3, 3.), (13.7, 3.), (14.4, 5.6), (16.7, 6.6), (19.1, 5.3), (20.8, 8.2), (18.8, 10.2), (18.8, 13.8),
                    (20.8, 15.8), (19.1, 18.7), (16.7, 17.4), (14.4, 18.4), (13.7, 21.), (10.3, 21.), (9.6, 18.4), (7.3, 17.4),
                    (4.9, 18.7), (3.2, 15.8), (5.2, 13.8), (5.2, 10.2), (3.2, 8.2), (4.9, 5.3), (7.3, 6.6), (9.6, 5.6),
                ],
                true,
            ),
        ],
        '\u{e71c}' => &[InkLine(&[(4., 5.), (20., 5.), (14., 12.5), (14., 19.), (10., 17.), (10., 12.5)], true)],
        '\u{e71e}' => &[InkRing(10.5, 10.5, 6.5), InkLine(&[(15.3, 15.3), (20., 20.)], false)],
        '\u{e72c}' => &[InkArc(12., 12., 7.5, 30., 320.), InkLine(&[(18.5, 3.5), (18., 7.5), (14., 7.)], false)],
        '\u{e895}' => &[
            InkArc(12., 12., 7.5, 200., 330.),
            InkLine(&[(16.3, 2.9), (18.5, 8.2), (13.2, 8.6)], false),
            InkArc(12., 12., 7.5, 20., 150.),
            InkLine(&[(7.7, 21.1), (5.5, 15.8), (10.8, 15.4)], false),
        ],
        '\u{e777}' => &[InkArc(12., 12.5, 7.5, 210., 480.), InkLine(&[(4.2, 4.6), (5.5, 8.8), (9.8, 7.8)], false)],
        // Marks.
        '\u{e735}' => &[InkLine(
            &[(12., 3.), (14.4, 8.7), (20.6, 9.3), (15.9, 13.3), (17.3, 19.4), (12., 16.2), (6.7, 19.4), (8.1, 13.3), (3.4, 9.3), (9.6, 8.7)],
            true,
        )],
        '\u{e7ba}' => &[InkLine(&[(12., 3.5), (21.5, 20.), (2.5, 20.)], true), InkLine(&[(12., 9.5), (12., 14.)], false), InkDot(12., 17., 1.2)],
        '\u{e946}' => &[InkRing(12., 12., 9.), InkLine(&[(12., 11.), (12., 16.5)], false), InkDot(12., 7.8, 1.2)],
        '\u{e945}' => &[InkLine(&[(13.5, 2.5), (5., 13.5), (11., 13.5), (10.5, 21.5), (19., 10.), (13., 10.)], true)],
        '\u{ea80}' => &[
            InkArc(12., 9.5, 6.5, 135., 405.),
            InkLine(&[(7.4, 14.1), (9.3, 16.5), (14.7, 16.5), (16.6, 14.1)], false),
            InkLine(&[(10., 19.5), (14., 19.5)], false),
        ],
        '\u{e9d9}' => &[InkLine(&[(2.5, 12.), (7., 12.), (9.5, 5.5), (13.5, 18.5), (16., 10.), (17.5, 12.), (21.5, 12.)], false)],
        '\u{e916}' => &[
            InkRing(12., 13.5, 7.5),
            InkLine(&[(12., 13.5), (12., 9.5)], false),
            InkLine(&[(9.5, 2.5), (14.5, 2.5)], false),
            InkLine(&[(12., 2.5), (12., 6.)], false),
            InkLine(&[(18., 6.5), (19.5, 5.)], false),
        ],
        // Things.
        '\u{e74d}' => &[
            InkLine(&[(4., 6.5), (20., 6.5)], false),
            InkLine(&[(9., 6.5), (9.5, 3.5), (14.5, 3.5), (15., 6.5)], false),
            InkLine(&[(6., 6.5), (7., 20.5), (17., 20.5), (18., 6.5)], false),
            InkLine(&[(10., 10.5), (10., 16.5)], false),
            InkLine(&[(14., 10.5), (14., 16.5)], false),
        ],
        '\u{e74e}' => &[
            InkBox(3.5, 3.5, 17., 17., 2.5),
            InkLine(&[(7.5, 3.5), (7.5, 8.5), (15., 8.5), (15., 3.5)], false),
            InkLine(&[(7., 20.5), (7., 14.), (17., 14.), (17., 20.5)], false),
        ],
        '\u{e765}' => &[
            InkBox(2.5, 6., 19., 12., 2.5),
            InkDot(6.5, 10., 0.9),
            InkDot(9.5, 10., 0.9),
            InkDot(12.5, 10., 0.9),
            InkDot(15.5, 10., 0.9),
            InkDot(18., 10., 0.9),
            InkLine(&[(8., 14.), (16., 14.)], false),
        ],
        '\u{e962}' => &[InkBox(6.5, 3., 11., 18., 5.5), InkLine(&[(12., 6.5), (12., 10.)], false)],
        '\u{e767}' => &[
            InkLine(&[(4., 9.5), (8., 9.5), (13., 5.), (13., 19.), (8., 14.5), (4., 14.5)], true),
            InkArc(13., 12., 4., -40., 40.),
            InkArc(13., 12., 7.5, -45., 45.),
        ],
        '\u{e774}' => &[
            InkRing(12., 12., 9.),
            InkLine(&[(3., 12.), (21., 12.)], false),
            InkArc(12., 12., 9., 0., 0.),
            InkLine(
                &[(12., 3.), (14.6, 5.5), (15.8, 9.), (16., 12.), (15.8, 15.), (14.6, 18.5), (12., 21.), (9.4, 18.5), (8.2, 15.), (8., 12.), (8.2, 9.), (9.4, 5.5)],
                true,
            ),
        ],
        '\u{e7b3}' => &[
            InkLine(
                &[(2., 12.), (4.5, 9.), (8., 6.8), (12., 6.), (16., 6.8), (19.5, 9.), (22., 12.), (19.5, 15.), (16., 17.2), (12., 18.), (8., 17.2), (4.5, 15.)],
                true,
            ),
            InkRing(12., 12., 3.),
        ],
        '\u{e7f4}' => &[InkBox(3., 4., 18., 12.5, 2.), InkLine(&[(12., 16.5), (12., 19.5)], false), InkLine(&[(8., 20.), (16., 20.)], false)],
        '\u{e7fc}' => &[
            InkBox(2., 7., 20., 11., 5.5),
            InkLine(&[(6., 12.5), (10., 12.5)], false),
            InkLine(&[(8., 10.5), (8., 14.5)], false),
            InkDot(15., 11.3, 1.2),
            InkDot(17.6, 13.8, 1.2),
        ],
        '\u{e740}' => &[
            InkBox(3.5, 13.5, 7., 7., 1.5),
            InkLine(&[(9., 15.), (19., 5.)], false),
            InkLine(&[(13., 5.), (19., 5.), (19., 11.)], false),
        ],
        '\u{e8a9}' => &[InkBox(4., 4., 7., 7., 1.5), InkBox(13., 4., 7., 7., 1.5), InkBox(4., 13., 7., 7., 1.5), InkBox(13., 13., 7., 7., 1.5)],
        '\u{e80a}' => &[
            InkBox(3.5, 3.5, 4.5, 4.5, 1.),
            InkBox(9.75, 3.5, 4.5, 4.5, 1.),
            InkBox(16., 3.5, 4.5, 4.5, 1.),
            InkBox(3.5, 9.75, 4.5, 4.5, 1.),
            InkBox(9.75, 9.75, 4.5, 4.5, 1.),
            InkBox(16., 9.75, 4.5, 4.5, 1.),
            InkBox(3.5, 16., 4.5, 4.5, 1.),
            InkBox(9.75, 16., 4.5, 4.5, 1.),
            InkBox(16., 16., 4.5, 4.5, 1.),
        ],
        '\u{e91b}' => &[
            InkBox(3., 4.5, 18., 15., 2.5),
            InkLine(&[(3.5, 17.), (9., 11.5), (13., 15.5), (15.5, 13.), (20.5, 18.)], false),
            InkRing(16., 9., 1.6),
        ],
        '\u{e893}' => &[InkLine(&[(5., 5.5), (15., 12.), (5., 18.5)], true), InkLine(&[(19., 5.5), (19., 18.5)], false)],
        '\u{e896}' => &[
            InkLine(&[(12., 3.5), (12., 15.)], false),
            InkLine(&[(7., 10.), (12., 15.), (17., 10.)], false),
            InkLine(&[(4., 16.), (4., 20.), (20., 20.), (20., 16.)], false),
        ],
        '\u{e898}' => &[
            InkLine(&[(12., 15.), (12., 3.5)], false),
            InkLine(&[(7., 8.5), (12., 3.5), (17., 8.5)], false),
            InkLine(&[(4., 16.), (4., 20.), (20., 20.), (20., 16.)], false),
        ],
        '\u{e8a5}' => &[
            InkLine(&[(6., 2.5), (14., 2.5), (19., 7.5), (19., 21.5), (6., 21.5)], true),
            InkLine(&[(14., 2.5), (14., 7.5), (19., 7.5)], false),
            InkLine(&[(9., 12.), (16., 12.)], false),
            InkLine(&[(9., 16.), (16., 16.)], false),
        ],
        '\u{e8b1}' => &[
            InkRing(7., 5., 2.2),
            InkRing(7., 19., 2.2),
            InkRing(17., 6., 2.2),
            InkLine(&[(7., 7.2), (7., 16.8)], false),
            InkLine(&[(17., 8.2), (17., 10.), (15.5, 12.), (9., 14.5), (7.5, 16.)], false),
        ],
        '\u{e8b7}' => &[InkLine(&[(3., 6.), (9.5, 6.), (11.5, 8.5), (21., 8.5), (21., 19.), (3., 19.)], true)],
        '\u{e8bd}' => &[
            InkLine(&[(6., 4.), (18., 4.), (21., 7.), (21., 14.), (18., 17.), (11., 17.), (7., 20.5), (7., 17.), (6., 17.), (3., 14.), (3., 7.)], true),
        ],
        '\u{e943}' => &[InkLine(&[(8., 6.5), (2.5, 12.), (8., 17.5)], false), InkLine(&[(16., 6.5), (21.5, 12.), (16., 17.5)], false), InkLine(&[(13.5, 4.5), (10.5, 19.5)], false)],
        '\u{e950}' => &[
            InkBox(6., 6., 12., 12., 2.),
            InkBox(9.5, 9.5, 5., 5., 1.),
            InkLine(&[(9.5, 3.), (9.5, 6.)], false),
            InkLine(&[(14.5, 3.), (14.5, 6.)], false),
            InkLine(&[(9.5, 18.), (9.5, 21.)], false),
            InkLine(&[(14.5, 18.), (14.5, 21.)], false),
            InkLine(&[(3., 9.5), (6., 9.5)], false),
            InkLine(&[(3., 14.5), (6., 14.5)], false),
            InkLine(&[(18., 9.5), (21., 9.5)], false),
            InkLine(&[(18., 14.5), (21., 14.5)], false),
        ],
        _ => return None,
    })
}

/// Draws `s` (one Segoe icon code point) at `center`, `size` points across, if this set has
/// it. False when it hasn't: the caller then draws it from the font.
fn draw_icon(p: &egui::Painter, center: Pos2, s: &str, size: f32, color: Color32) -> bool {
    let mut chars = s.chars();
    let (Some(glyph), None) = (chars.next(), chars.next()) else { return false };
    let Some(ink) = icon_ink(glyph) else { return false };
    // The font's small glyphs (window buttons, chevrons) sat in a bigger box than they drew:
    // drawn ones that small would be specks.
    let size = if size < 11. { size * 1.4 } else { size };
    let k = size / 21.;
    let at = |x: f32, y: f32| center + vec2(x - 12., y - 12.) * k;
    let width = (size * 0.082).clamp(1.1, 2.4);
    let stroke = Stroke::new(width, color);
    // Round joins and ends: a dot of the stroke's width at every corner.
    let joint = |q: Pos2| p.circle_filled(q, width * 0.5, color);
    let poly = |pts: Vec<Pos2>, closed: bool| {
        for &q in &pts {
            joint(q);
        }
        if closed {
            p.add(egui::Shape::closed_line(pts, stroke));
        } else {
            p.add(egui::Shape::line(pts, stroke));
        }
    };
    for part in ink {
        match *part {
            InkLine(pts, closed) => poly(pts.iter().map(|&(x, y)| at(x, y)).collect(), closed),
            InkRing(x, y, r) => {
                p.circle_stroke(at(x, y), r * k, stroke);
            }
            InkDot(x, y, r) => {
                p.circle_filled(at(x, y), (r * k).max(width * 0.6), color);
            }
            InkBox(x, y, w, h, r) => {
                let rect = Rect::from_min_max(at(x, y), at(x + w, y + h));
                p.rect_stroke(rect, r * k, stroke, StrokeKind::Middle);
            }
            InkArc(x, y, r, from, to) => {
                if (to - from).abs() < 0.01 {
                    continue;
                }
                let steps = ((to - from).abs() / 8.).ceil().max(4.) as usize;
                let pts = (0..=steps)
                    .map(|i| {
                        let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
                        at(x + r * a.cos(), y + r * a.sin())
                    })
                    .collect();
                poly(pts, false);
            }
        }
    }
    true
}

/// True when `font` is the icon font.
fn is_icon_font(font: &FontId) -> bool {
    matches!(&font.family, FontFamily::Name(name) if &**name == "icons")
}
