//! The simple light in a house on the street: a room with a window or a lamp seen facing it and facing away, and a dark
//! room behind a wall from the sunlit street. Against the trace of the lighting set over the same picture (without the
//! set's openings and room level, which this bench does not make) and against the light followed ray by ray.

use super::*;

const PLACES: [&str; 2] = ["the floor", "the side wall"];
/// The room seen facing the window (or the lamp), and facing away from it; both see the two places.
const FACING: (V3, f32) = ([4.0, -3.4, 1.6], 90.0);
const AWAY: (V3, f32) = ([4.0, 4.6, 1.6], -90.0);
/// In the room without a window; in the street, along the house.
const DARK: (V3, f32) = ([8.3, 4.6, 1.6], -90.0);
const STREET: [(V3, f32); 2] = [([1.0, 9.5, 1.7], -20.0), ([4.0, 11.5, 1.7], -90.0)];

type Box3 = (V3, V3, V3);
/// The places: a box about the surface and its normal.
const LIT_ROOM: [Box3; 2] = [([3.0, -1.0, 0.0], [5.0, 0.6, 0.2], [0.0, 0.0, 1.0]), ([6.1, -0.5, 0.4], [6.3, 1.5, 1.9], [-1.0, 0.0, 0.0])];
const DARK_ROOM: [Box3; 2] = [([7.0, -1.5, 0.0], [9.8, 1.5, 0.2], [0.0, 0.0, 1.0]), ([10.2, -1.5, 0.4], [10.4, 1.5, 1.9], [-1.0, 0.0, 0.0])];

fn mean_at(seen: &Seen, means: &[f32], (lo, hi, m): Box3) -> f32 {
    let on: Vec<f32> = seen
        .at
        .iter()
        .zip(means)
        .filter_map(|(a, l)| a.filter(|(p, n)| dot(*n, m) > 0.5 && (0..3).all(|k| (lo[k]..hi[k]).contains(&p[k]))).map(|_| *l))
        .collect();
    assert!(on.len() >= 3, "{} probes at {lo:?}", on.len());
    on.iter().sum::<f32>() / on.len() as f32
}
fn at(b: [Box3; 2]) -> impl Fn(&Seen, &[f32]) -> [f32; 2] + Copy {
    move |seen, means| b.map(|b| mean_at(seen, means, b))
}
fn far(a: f32, b: f32) -> f32 {
    (a / b).max(b / a)
}
/// What each place should get: the mean over a few points of it.
fn truth(s: &Scene, boxes: [Box3; 2], day: f32) -> [f32; 2] {
    boxes.map(|(lo, hi, n)| {
        let mut sum = 0.0;
        for i in 0..4 {
            let f = [(i % 2) as f32 * 0.5 + 0.25, (i / 2) as f32 * 0.5 + 0.25];
            let mut p: V3 = std::array::from_fn(|k| lo[k] + (hi[k] - lo[k]) * f[k.min(1)]);
            if n[2] > 0.5 {
                p[2] = 0.1;
            } else {
                (p[0], p[2]) = (0.5 * (lo[0] + hi[0]), lo[2] + (hi[2] - lo[2]) * f[0]);
            }
            sum += s.truth(p, n, day) / 4.0;
        }
        sum
    })
}

/// The house by night, a lamp by the window's wall of the room.
fn lamp_house(power: f32) -> Scene {
    let mut s = house();
    let at = [5.2, 4.5, 2.2];
    s.lamp = Some((at, power));
    if power > 0.0 {
        s.glow.push((s.solids.len(), 20.0 * power));
    }
    s.solids.push(Solid(along(at, [1.0; 3], -0.05), along(at, [1.0; 3], 0.05), 0.5));
    s
}
pub(super) const NIGHT: f32 = 0.0005;
pub(super) const LAMP: f32 = 1000.0;

/// Facing the light, away from it, facing it again; the camera turns and walks round the room between them, in 0.8 s.
fn both_ways(b: &mut Bench) -> [[f32; 2]; 3] {
    let way: Vec<Seen> = (0..=24).map(|i| turning(b, i as f32 / 24.0)).collect();
    b.stay_at(&way[0], 60, at(LIT_ROOM));
    way.iter().for_each(|s| b.go(s, false));
    b.stay_at(&way[24], 60, at(LIT_ROOM));
    way.iter().rev().for_each(|s| b.go(s, false));
    let facing = b.stay_at(&way[0], 80, at(LIT_ROOM));
    way.iter().for_each(|s| b.go(s, false));
    let away = b.stay_at(&way[24], 80, at(LIT_ROOM));
    way.iter().rev().for_each(|s| b.go(s, false));
    [facing, away, b.stay_at(&way[0], 80, at(LIT_ROOM))]
}
/// The camera on its way from facing the light (0) to facing away (1).
fn turning(b: &Bench, f: f32) -> Seen {
    b.look(std::array::from_fn(|k| FACING.0[k] + (AWAY.0[k] - FACING.0[k]) * f), FACING.1 + (AWAY.1 - FACING.1) * f)
}

/// The house by day, a dim lamp in the room with the window (the trace holds a hit under what is lit about the probe, and
/// so gives a black room nothing).
fn day_house() -> Scene {
    let mut s = house();
    s.lamp = Some(([3.2, 1.0, 2.5], 60.0));
    s
}

fn turned(what: &str, day: f32, scene: fn() -> Scene) {
    let simple = both_ways(&mut Bench::of(Way::Simple, day, scene()));
    let now = both_ways(&mut Bench::of(Way::Now, day, scene()));
    let trace = both_ways(&mut Bench::of(Way::Trace, day, scene()));
    let truth = truth(&scene(), LIT_ROOM, day);
    for (i, place) in PLACES.iter().enumerate() {
        let row = |v: &[[f32; 2]; 3]| format!("{:.3} / {:.3} / {:.3}", v[0][i], v[1][i], v[2][i]);
        println!("{what}, {place}: facing / away / facing again: simple {}, the normal light {}, its trace alone {}, should be {:.3}", row(&simple), row(&now), row(&trace), truth[i]);
    }
    for (way, got) in [("simple", simple), ("normal", now)] {
        for (i, place) in PLACES.iter().enumerate() {
            let turn = far(got[2][i], got[1][i]);
            assert!(turn < if way == "normal" { 1.5 } else { 1.3 }, "{way}, {what}, {place}: {turn:.2} times between the two views");
            for v in [1, 2] {
                let level = far(got[v][i], truth[i]);
                let most = if way == "normal" { 3.0 } else { 2.5 };
                assert!(level < most, "{way}, {what}, {place}, view {v}: {level:.2} times from what it should be");
            }
        }
    }
}

/// A room with a window keeps its light when the camera turns away from the window: within 1.3 times (the normal light
/// 1.5), and within 2.5 times (3) of the light followed ray by ray.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_room_keeps_its_windows_light() {
    turned("by day, a window", 1.0, day_house);
}

/// The same by night with a lamp behind the camera or before it.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_room_keeps_its_lamps_light() {
    turned("by night, a lamp", NIGHT, || lamp_house(LAMP));
}

/// A room without a window, a wall of 0.15 m from the sunlit street and from the room with one: after both have been
/// seen, 45 frames after a cut into it, it has under 5 % of the other room's light, facing either way.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_dark_room_by_the_street_stays_dark() {
    [Way::Simple, Way::Now].into_iter().for_each(dark_room);
}
fn dark_room(way: Way) {
    let mut b = Bench::of(way, 1.0, day_house());
    b.openings = vec![WINDOW];
    let none = |_: &Seen, _: &[f32]| [0.0; 1];
    let looks = STREET.map(|(e, y)| b.look(e, y));
    for l in &looks {
        b.stay_at(l, 40, none);
    }
    let (facing, away, dark, back) = (b.look(FACING.0, FACING.1), b.look(AWAY.0, AWAY.1), b.look(DARK.0, DARK.1), b.look([8.3, -3.4, 1.6], 90.0));
    b.stay_at(&facing, 60, none);
    let lit = b.stay_at(&away, 60, at(LIT_ROOM));
    b.go(&dark, false);
    b.go(&dark, true);
    let first = at(DARK_ROOM)(&dark, &b.means);
    b.stay_at(&dark, 29, none);
    let soon = b.stay_at(&dark, 16, at(DARK_ROOM));
    let later = b.stay_at(&dark, 120, at(DARK_ROOM));
    let turned = b.stay_at(&back, 80, at(DARK_ROOM));
    println!("{way:?}: the room with a window {lit:.3?}; the dark one on the cut {first:.4?}, after 45 frames {soon:.4?}, after 165 {later:.4?}, turned round {turned:.4?}");
    for i in 0..2 {
        for (when, l) in [("after 45 frames", soon), ("after 165", later), ("turned round", turned)] {
            assert!(l[i] < 0.05 * lit[i], "{way:?}, {}, {when}: {:.4} against {:.4}", PLACES[i], l[i], lit[i]);
        }
    }
}

/// The window of the room, as the title's opening.
pub(super) const WINDOW: [V3; 4] = [[2.3, 5.07, 1.0], [4.4, 5.07, 1.0], [4.4, 5.07, 2.3], [2.3, 5.07, 2.3]];

/// The house by day, an awning over the window's side of the street: no sun comes in, and no lamp is lit.
fn shaded_house() -> Scene {
    let mut s = house();
    s.solids.push(Solid([-2.0, 5.4, 2.6], [9.0, 10.5, 2.7], 0.3));
    s
}

/// A room by day whose window has been behind the camera since it was loaded has its light: over a third of what it has
/// once the window has been seen, and not over twice that.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_window_never_seen_lights_the_room() {
    let mut levels = Vec::new();
    for (what, way, openings) in [("without the openings", Way::Simple, vec![]), ("with them", Way::Simple, vec![WINDOW]), ("with them", Way::Trace, vec![WINDOW])] {
        let mut b = Bench::of(way, 1.0, shaded_house());
        b.openings = openings;
        let away = b.look(AWAY.0, AWAY.1);
        b.go(&away, true);
        let soon = b.stay_at(&away, 30, at(LIT_ROOM));
        let never = b.stay_at(&away, 400, at(LIT_ROOM));
        let walk: Vec<Seen> = (0..=24).map(|i| turning(&b, i as f32 / 24.0)).collect();
        walk.iter().rev().for_each(|s| b.go(s, false));
        b.stay_at(&walk[0], 80, at(LIT_ROOM));
        walk.iter().for_each(|s| b.go(s, false));
        let seen = b.stay_at(&away, 80, at(LIT_ROOM));
        println!("{way:?} {what}: after 30 frames {soon:.4?}, after 430 {never:.4?}, once the window was seen {seen:.4?}");
        levels.push((never, seen));
    }
    println!("should be {:.3?}", truth(&shaded_house(), LIT_ROOM, 1.0));
    for i in 0..2 {
        let share = levels[1].0[i] / levels[1].1[i];
        assert!((0.33..2.0).contains(&share), "{}: {share:.2} of its light", PLACES[i]);
    }
}

/// Into the room from the street by a cut: from the second frame on (at the first no camera has seen the room: the normal
/// light, printed, starts from nothing too) it has 0.3 to five times its settled light, within 1.5 times after 30, and once settled the light does not grow as our own comes round (under 3 % from frame 330 to 1030).
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_cut_into_a_room_does_not_flash_and_its_light_does_not_grow() {
    let cut = |way: Way, day: f32, scene: Scene| {
        let mut b = Bench::of(way, day, scene);
        let (street, facing) = (b.look(STREET[1].0, STREET[1].1), b.look(FACING.0, FACING.1));
        b.stay_at(&street, 60, |_, _| [0.0; 1]);
        let first: Vec<[f32; 2]> = (0..30).map(|i| (b.go(&facing, i == 1), at(LIT_ROOM)(&facing, &b.means)).1).collect();
        let settled = b.stay_at(&facing, 50, at(LIT_ROOM));
        (first, settled, [250, 700].map(|n| b.stay_at(&facing, n, at(LIT_ROOM))))
    };
    let mut runs = Vec::new();
    for (what, day, scene) in [("by day", 1.0, day_house as fn() -> Scene), ("by night", NIGHT, || lamp_house(LAMP))] {
        for way in [Way::Trace, Way::Simple, Way::Now] {
            let (first, settled, later) = cut(way, day, scene());
            println!("{what}, {way:?}: the first frames in the room {:.3?}, the 10th {:.3?}, the 30th {:.3?}, settled {settled:.3?}, after 330 and 1030 frames {later:.4?}", &first[..4], first[9], first[29]);
            if way != Way::Trace {
                runs.push((format!("{what}, {way:?}"), first, settled, later));
            }
        }
    }
    for (what, first, settled, later) in runs {
        for i in 0..2 {
            assert!(far(first[29][i], settled[i]) < 1.5, "{what}, {}: not settled after 30 frames", PLACES[i]);
            for (f, l) in first.iter().enumerate() {
                assert!((if f == 0 { 0.0 } else { 0.3 }..5.0).contains(&(l[i] / settled[i])), "{what}, {}, frame {f}: {:.3} against {:.3}", PLACES[i], l[i], settled[i]);
            }
            assert!((later[0][i] / settled[i] - 1.0).abs() < 0.1, "{what}, {}: {settled:?} then {later:?}", PLACES[i]);
        }
        // (Of the two places together: each swings by some 4 % from one stretch of frames to another.)
        let grown = (later[1][0] + later[1][1]) / (later[0][0] + later[0][1]);
        assert!((0.9..1.03).contains(&grown), "{what}: {settled:?} then {later:?}");
    }
}

/// A lamp switched off leaves under 0.3 of its light after a second and a tenth or less after two, whether
/// the camera faces it or not.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_lamp_switched_off_fades() {
    [Way::Simple, Way::Now].into_iter().for_each(switched_off);
}
fn switched_off(way: Way) {
    let mut worst = Vec::new();
    for (what, (e, y), (e2, y2)) in [("facing it", FACING, AWAY), ("facing away", AWAY, FACING)] {
        let mut b = Bench::of(way, NIGHT, lamp_house(LAMP));
        let (before, seen) = (b.look(e2, y2), b.look(e, y));
        b.stay_at(&before, 60, at(LIT_ROOM));
        let on = b.stay_at(&seen, 80, at(LIT_ROOM));
        b.scene = lamp_house(0.0);
        let seen = b.look(e, y);
        let mut left = Vec::new();
        for f in 1..=60 {
            b.go(&seen, false);
            if f % 15 == 0 {
                let now = at(LIT_ROOM)(&seen, &b.means);
                left.push([now[0] / on[0], now[1] / on[1]]);
            }
        }
        println!("{way:?}, {what}: on {on:.3?}, the share left after 0.5, 1, 1.5 and 2 s {left:.3?}");
        worst.push((what, left));
    }
    for (what, left) in worst {
        for i in 0..2 {
            assert!(left[1][i] < 0.3 && left[3][i] < 0.1, "{way:?}, {what}, {}: {left:.3?}", PLACES[i]);
        }
    }
}

/// The lit room's light from one frame to the next, the camera still, with a sign of a few pixels a thousand times
/// brighter than the walls in it: the 95th of 100 changes is 4.5 % or less at each place (the normal light: printed).
/// The player's figure, bright, changes the light by under a tenth.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_bright_speck_does_not_flash_and_the_figure_is_not_kept() {
    let speck = || {
        let mut s = lamp_house(LAMP);
        s.glow.push((s.solids.len(), 100_000.0));
        s.solids.push(Solid([0.12, 2.0, 1.5], [0.16, 2.03, 1.53], 0.5));
        s
    };
    let steady = |way: Way, scene: Scene, look: (V3, f32)| {
        let mut b = Bench::of(way, NIGHT, scene);
        let seen = b.look(look.0, look.1);
        b.stay_at(&seen, 80, at(LIT_ROOM));
        let runs: Vec<[f32; 2]> = (0..101).map(|_| (b.go(&seen, false), at(LIT_ROOM)(&seen, &b.means)).1).collect();
        std::array::from_fn::<(f32, f32), 2, _>(|i| {
            let mean = runs.iter().map(|r| r[i]).sum::<f32>() / runs.len() as f32;
            let mut change: Vec<f32> = runs.windows(2).map(|w| (w[1][i] - w[0][i]).abs() / mean).collect();
            change.sort_by(f32::total_cmp);
            (mean, change[95])
        })
    };
    let now = steady(Way::Now, speck(), FACING);
    let (plain, simple, trace) = (steady(Way::Simple, lamp_house(LAMP), FACING), steady(Way::Simple, speck(), FACING), steady(Way::Trace, speck(), FACING));
    println!("(mean, p95 change): simple without the speck {plain:.4?}, with it {simple:.4?}, the normal light with it {now:.4?}, its trace alone {trace:.4?}");
    let figure = |bright: f32| {
        let mut s = lamp_house(LAMP);
        s.figure = Some(s.solids.len());
        s.glow.push((s.solids.len(), bright));
        s.solids.push(Solid([2.2, 1.0, 0.1], [2.7, 1.4, 1.8], 0.3));
        steady(Way::Simple, s, FACING)
    };
    let (dull, bright) = (figure(0.0), figure(5000.0));
    println!("the figure dull {dull:.4?}, bright {bright:.4?}");
    for i in 0..2 {
        assert!(simple[i].1 < 0.045, "{}: {:.4} a frame", PLACES[i], simple[i].1);
        assert!(now[i].1 < 0.055, "{}: the normal light {:.4} a frame", PLACES[i], now[i].1);
        assert!(far(bright[i].0, dull[i].0) < 1.1, "{}: the figure lights the room: {dull:?}, {bright:?}", PLACES[i]);
    }
}

/// A room without a window, a lamp in it, has the same light under a sky a hundred times brighter (within 5 %).
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_closed_room_takes_nothing_from_the_sky() {
    let room = |day: f32| {
        let mut s = house();
        s.lamp = Some(([8.3, 3.0, 2.2], LAMP));
        let mut b = Bench::of(Way::Simple, 0.1, s);
        let seen = b.look(DARK.0, DARK.1);
        b.cube = cube(&b.card, day, 0.0);
        b.stay_at(&seen, 60, at(DARK_ROOM))
    };
    let (dim, bright) = (room(0.1), room(10.0));
    println!("a closed room, a dim sky {dim:.3?}, a bright one {bright:.3?}");
    for i in 0..2 {
        assert!(far(dim[i], bright[i]) < 1.05, "{}: {dim:?}, {bright:?}", PLACES[i]);
    }
}

/// The lit wall of a street by night: a lamp over the pavement, seen facing it and facing away. Within 1.6 times, as
/// the street by day.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_street_lamps_light_does_not_follow_the_view() {
    let lit = |power: f32| {
        let mut s = scene();
        s.lamp = (power > 0.0).then_some(([-1.0, 6.5, 4.5], power));
        s
    };
    let ways = |way: Way, power: f32| super::both_ways(&mut Bench::of(way, NIGHT, lit(power)));
    let now = ways(Way::Now, 20_000.0);
    let (simple, trace, dark) = (ways(Way::Simple, 20_000.0), ways(Way::Trace, 20_000.0), ways(Way::Simple, 0.0));
    for (i, place) in super::PLACES.iter().enumerate() {
        let row = |v: &[[f32; 3]; 3]| format!("{:.3} / {:.3} / {:.3}", v[0][i], v[1][i], v[2][i]);
        println!("by night, {place}: facing / away / facing again: simple {}, the normal light {}, its trace alone {}, no lamp {}", row(&simple), row(&now), row(&trace), row(&dark));
    }
    for (i, place) in super::PLACES.iter().enumerate() {
        let turn = far(simple[2][i], simple[1][i]);
        assert!(turn < 1.6, "{place}: {turn:.2} times between the two views");
        let turn = far(now[2][i], now[1][i]);
        assert!(turn < 1.6, "the normal light, {place}: {turn:.2} times between the two views");
        assert!(simple[1][i] > 5.0 * dark[1][i], "{place}: the lamp gives nothing");
    }
}

/// The passes' time with every probe of the title's medium quality lit (four a tile), in the street by day and by night
/// and in the room: the least and the most of a few goes, the whole as in play, then the least of each pass alone.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn the_time_on_the_card() {
    let street = || super::scene();
    let views: [(&str, f32, Scene, (V3, f32)); 3] =
        [("the street by day", 1.0, street(), super::FACING), ("the street by night", NIGHT, street(), super::FACING), ("the room", NIGHT, lamp_house(LAMP), FACING)];
    for (what, day, scene, look) in views {
        let mut scene = Some(scene);
        for way in [Way::Simple, Way::Trace, Way::Now] {
            let s = scene.take().unwrap_or_else(|| if what == "the room" { lamp_house(LAMP) } else { street() });
            let mut b = Bench::of(way, day, s);
            let mut seen = b.look(look.0, look.1);
            b.stay_at(&seen, 20, |_, _| [0.0; 1]);
            seen.records = seen.records.repeat(4);
            b.sets = 4;
            b.passes.iter_mut().filter(|p| p.1[0] == PROBES).for_each(|p| p.1[0] *= 4);
            b.repeat = 400;
            // The camera stands: the occupancy grid's window does not move.
            b.passes.retain(|p| p.1 != [16, 16, 16]);
            let whole = b.passes.clone();
            let mut took = |passes: &[(ID3D12PipelineState, [u32; 3], bool)]| {
                b.passes = passes.to_vec();
                let mut t: Vec<f64> = (0..7).map(|_| (b.go(&seen, false), b.took).1).collect();
                t.sort_by(f64::total_cmp);
                (t[0], t[6])
            };
            let (least, most) = took(&whole);
            let each: Vec<f64> = whole.chunks(1).map(|p| took(p).0).collect();
            println!("{what}, {way:?}, {} probes: {least:.4} to {most:.4} ms; each pass {each:.4?}", PROBES * 4);
        }
    }
}

/// The room with what stands close to its side wall: a fan's bars, a board leaning, a chest, a beam under the ceiling, all
/// moved by `by` against the grid's cells.
fn cluttered(lit: Scene, by: V3) -> Scene {
    let mut s = lit;
    for k in 0..5 {
        let z = 0.9 + 0.17 * k as f32;
        s.solids.push(Solid([5.83, -0.4, z], [5.86, 0.4, z + 0.03], 0.1));
        s.solids.push(Solid([5.83, -0.38 + 0.18 * k as f32, 0.85], [5.86, -0.35 + 0.18 * k as f32, 1.65], 0.1));
    }
    s.solids.push(Solid([6.02, -3.0, 0.1], [6.06, -1.7, 2.2], 0.6));
    s.solids.push(Solid([5.65, 1.3, 0.1], [6.2, 2.4, 0.9], 0.2));
    s.solids.push(Solid([5.9, -3.88, 2.6], [6.2, 5.07, 2.86], 0.3));
    for Solid(lo, hi, _) in &mut s.solids {
        (*lo, *hi) = (along(*lo, by, 1.0), along(*hi, by, 1.0));
    }
    for (lo, hi) in &mut s.rooms {
        (*lo, *hi) = (along(*lo, by, 1.0), along(*hi, by, 1.0));
    }
    if let Some((at, _)) = &mut s.lamp {
        *at = along(*at, by, 1.0);
    }
    s
}

/// The light on the plain side wall behind a fan, a board, a chest and under a beam is as smooth as it should be, wherever
/// the walls lie in the grid's cells: against the light followed ray by ray next to no probe has under 0.6 of the wall within
/// 1.2 m of it, nor a step of over 1.4 times to the probe beside it that should not be there (the normal light, by its
/// opening alone: 0.5 and 1.8), and where one of them fills the cell before the wall the light is over three quarters of
/// the rest of the wall's.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_plain_wall_has_no_patches() {
    let mut worst = Vec::new();
    for by in [[0.0, 0.0, 0.0], [-0.17, 0.21, 0.0], [0.28, -0.12, 0.13]] {
        for (what, day, scene) in [("by day", 1.0, day_house as fn() -> Scene), ("by night", NIGHT, || lamp_house(LAMP))] {
            for way in [Way::Simple, Way::Trace] {
                if way == Way::Trace && day < 1.0 {
                    continue;
                }
                // (The normal light by its opening alone, which is what the grid's cells stand before.)
                let mut b = Bench::of(way, day, cluttered(if way == Way::Trace { shaded_house() } else { scene() }, by));
                if way == Way::Trace {
                    b.openings = vec![WINDOW.map(|p| along(p, by, 1.0))];
                }
                let around = b.look(along([4.0, 3.0, 1.6], by, 1.0), -120.0);
                let window = b.look(along([3.0, -3.0, 1.6], by, 1.0), 90.0);
                let wall = b.look(along([1.5, 0.0, 1.5], by, 1.0), 0.0);
                b.stay_at(&around, 40, |_, _| [0.0; 1]);
                b.stay_at(&window, 40, |_, _| [0.0; 1]);
                let mut mean = vec![0.0; PROBES as usize];
                for i in 0..90 {
                    b.go(&wall, false);
                    if i >= 58 {
                        mean.iter_mut().zip(&b.means).for_each(|(m, l)| *m += l / 32.0);
                    }
                }
                let on: Vec<(usize, V3, V3)> =
                    (0..PROBES as usize).filter_map(|i| wall.at[i].filter(|(p, n)| n[0] < -0.5 && (p[0] - by[0] - 6.2).abs() < 0.01).map(|(p, n)| (i, p, n))).collect();
                let lit = &b.scene;
                let truth: Vec<f32> = std::thread::scope(|s| {
                    let parts: Vec<_> = on.chunks(on.len().div_ceil(8)).map(|c| s.spawn(move || c.iter().map(|(_, p, n)| lit.truth(*p, *n, day)).collect::<Vec<_>>())).collect();
                    parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
                });
                let on: Vec<(usize, f32)> = on.iter().zip(truth).map(|((i, ..), t)| (*i, mean[*i] / t)).collect();
                let mut ratios: Vec<f32> = on.iter().map(|r| r.1).collect();
                ratios.sort_by(f32::total_cmp);
                let median = ratios[ratios.len() / 2];
                // Each probe against the wall within 1.2 m of it, and against the probes beside it.
                let place = |i: usize| wall.at[i].unwrap().0;
                let mut holes: Vec<f32> = on
                    .iter()
                    .map(|(i, r)| {
                        let mut about: Vec<f32> = on.iter().filter(|(j, _)| dot(along(place(*i), place(*j), -1.0), along(place(*i), place(*j), -1.0)) < 1.44).map(|o| o.1).collect();
                        about.sort_by(f32::total_cmp);
                        r / about[about.len() / 2]
                    })
                    .collect();
                holes.sort_by(f32::total_cmp);
                let mut steps: Vec<f32> = on.windows(2).filter(|w| w[1].0 == w[0].0 + 1).map(|w| far(w[0].1, w[1].1).min(far(mean[w[0].0], mean[w[1].0]))).collect();
                steps.sort_by(f32::total_cmp);
                let (low, step) = (holes[holes.len() / 50], steps[steps.len() * 49 / 50]);
                // The wall in the fan's cells against the wall beside them.
                let level = |y: std::ops::Range<f32>| {
                    let of: Vec<f32> = on.iter().filter(|(i, _)| y.contains(&(place(*i)[1] - by[1])) && (0.9..1.6).contains(&(place(*i)[2] - by[2]))).map(|o| o.1).collect();
                    of.iter().sum::<f32>() / of.len() as f32
                };
                // The wall where something else fills the cell half a cell off it (the cause of the patches) against the rest.
                let filled = |i: usize| {
                    let (p, n) = wall.at[i].unwrap();
                    let cell = along(p, n, 0.25).map(|x| (x / 0.5).floor() * 0.5);
                    b.scene.solids.iter().any(|Solid(lo, hi, _)| lo[0] < p[0] - 0.01 && (0..3).all(|k| lo[k] < cell[k] + 0.5 && hi[k] > cell[k]) && hi[0] < p[0] + 0.01 && lo[0] > p[0] - 1.0)
                };
                let mean_of = |want: bool| {
                    let of: Vec<f32> = on.iter().filter(|(i, _)| filled(*i) == want).map(|o| o.1.ln()).collect();
                    (of.iter().sum::<f32>() / of.len() as f32).exp()
                };
                let full = mean_of(true) / mean_of(false);
                let fan = level(-0.4..0.4) / level(-1.5..-0.7).max(level(0.7..1.5));
                println!("{what}, moved by {by:?}, {way:?}: the median {median:.2} of what it should be; the darkest 50th against the wall about it {low:.2}, the 98th of 100 steps from probe to probe that should not be there {step:.2}; behind the fan {fan:.2} of the wall beside it; where a cell before the wall is filled {full:.2} of the rest");
                worst.push((format!("{what}, moved by {by:?}, {way:?}"), way, low, step, full));
            }
        }
    }
    for (what, way, low, step, full) in worst {
        assert!(full > 0.75, "{what}: patches where a cell before the wall is filled, {full:.2} of the rest");
        // (The normal light's rays end on what the screen shows, thicker than it is: some of its shade stays.)
        let (least, most) = if way != Way::Simple { (0.5, 1.8) } else { (0.6, 1.4) };
        assert!(low > least && step < most, "{what}: patches, {low:.2} of the wall about, steps of {step:.2}");
    }
}
