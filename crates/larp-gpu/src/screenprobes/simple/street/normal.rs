//! The normal light (the trace, with the lighting set's kept light) in the house: by day behind a sunlit curtain and with
//! the sun on the floor, and in the street by night. A view that does not show what lights the room must not be dark: each
//! view's light against the light followed ray by ray at the same probes.

use super::rooms::WINDOW;
use super::*;

/// The house, a curtain drawn before the window that the sun shines through.
fn curtained() -> Scene {
    let mut s = house();
    s.glow.push((s.solids.len(), 800.0));
    s.solids.push(Solid([2.1, 4.9, 0.85], [4.6, 4.95, 2.45], 0.6));
    s
}
/// A man between the camera and the window, as the title marks the player's figure.
fn with_a_man(mut s: Scene) -> Scene {
    s.figure = Some(s.solids.len());
    s.solids.push(Solid([3.5, -0.4, 0.1], [4.0, -0.1, 1.85], 0.25));
    s
}
/// A shop open to the street over its whole front, a sunlit house front across, no sun inside: a counter, shelves along
/// the walls. (The street's surfaces have about half the light of the title's distant ground, as in the game.)
fn shop() -> Scene {
    let solids = vec![
        Solid([-300.0, -300.0, -1.0], [300.0, 300.0, 0.1], 0.3),
        Solid([-20.0, -14.0, 0.0], [26.0, -12.8, 14.0], 0.5),
        Solid([-0.15, 0.0, 0.0], [0.13, 9.2, 3.1], 0.5),
        Solid([6.2, 0.0, 0.0], [6.4, 9.2, 3.1], 0.5),
        Solid([-0.15, 9.07, 0.0], [6.4, 9.3, 3.1], 0.5),
        Solid([-0.15, 0.0, 2.86], [6.4, 9.3, 3.1], 0.6),
        Solid([0.13, 0.07, 2.6], [6.2, 0.2, 2.86], 0.5),
        Solid([3.8, 3.2, 0.1], [4.6, 6.0, 1.1], 0.3),
        Solid([0.13, 2.0, 0.1], [0.55, 8.0, 2.0], 0.25),
    ];
    Scene { solids, rooms: vec![([0.13, 0.13, 0.1], [6.2, 9.07, 2.86])], ground: 6000.0, ..Default::default() }
}
/// Its front as the title's opening.
const FRONT: [V3; 4] = [[0.13, 0.13, 0.1], [6.2, 0.13, 0.1], [6.2, 0.13, 2.6], [0.13, 0.13, 2.6]];
const SHOP: [(&str, V3, f32); 4] =
    [("at the front from the back", [2.6, 8.4, 1.6], -90.0), ("at the front from the middle", [2.6, 4.4, 1.6], -90.0), ("along the shelves", [3.2, 1.2, 1.6], 125.0), ("away from the front", [2.6, 0.9, 1.6], 90.0)];

/// Round the room from its middle, and from its far end: at the window, along the walls, away from the window.
const VIEWS: [(&str, V3, f32); 5] = [
    ("at the window", [4.0, -3.4, 1.6], 90.0),
    ("at the wall by the window", [5.2, 0.5, 1.6], 78.0),
    ("at the side wall", [1.2, 1.8, 1.6], 0.0),
    ("away from the window", [4.0, 4.6, 1.6], -90.0),
    ("at the far corner", [5.0, 3.0, 1.6], -140.0),
];

/// The light the probes of a view gather and what they should, each the mean over every fifth probe inside.
fn gathered(b: &Bench, seen: &Seen, means: &[f32], day: f32) -> (f32, f32) {
    let on: Vec<(usize, V3, V3)> = seen.at.iter().enumerate().filter_map(|(i, a)| a.map(|(p, n)| (i, p, n))).step_by(23).collect();
    let scene = &b.scene;
    let should: f32 = std::thread::scope(|s| {
        let parts: Vec<_> = on.chunks(on.len().div_ceil(8)).map(|c| s.spawn(move || c.iter().map(|(_, p, n)| scene.truth(*p, *n, day)).sum::<f32>())).collect();
        parts.into_iter().map(|p| p.join().unwrap()).sum()
    });
    (on.iter().map(|o| means[o.0]).sum::<f32>() / on.len() as f32, should / on.len() as f32)
}
/// `frames` of a view, and each probe's light over the last 16.
fn settle(b: &mut Bench, seen: &Seen, frames: u32) -> Vec<f32> {
    let mut mean = vec![0.0; PROBES as usize];
    for i in 0..frames {
        b.go(seen, false);
        if i + 16 >= frames {
            mean.iter_mut().zip(&b.means).for_each(|(m, l)| *m += l / 16.0);
        }
    }
    mean
}
/// A picture by its probes' light: its brightness on the mean (of logarithms, what an exposure goes by).
fn picture(seen: &Seen, means: &[f32]) -> f32 {
    (seen.lit.iter().map(|&(own, rho, probe, _)| (own / K + rho * means[probe as usize]).max(1e-4).ln()).sum::<f32>() / seen.lit.len() as f32).exp()
}

/// What each view of a room by day gathers over what it should: at first sight and after a look round.
fn views_of<const N: usize>(way: Way, scene: fn() -> Scene, openings: &[[V3; 4]], views: [(&'static str, V3, f32); N]) -> Vec<(&'static str, f32, f32, f32)> {
    let mut b = Bench::of(way, 1.0, scene());
    b.openings = openings.to_vec();
    let looks = views.map(|(_, e, y)| b.look(e, y));
    // Each view alone, nothing seen before.
    let first: Vec<f32> = views
        .iter()
        .zip(&looks)
        .map(|(_, seen)| {
            let mut b = Bench::of(way, 1.0, scene());
            b.openings = openings.to_vec();
            b.go(seen, true);
            let l = settle(&mut b, seen, 60);
            let (got, should) = gathered(&b, seen, &l, 1.0);
            got / should
        })
        .collect();
    for seen in looks.iter().chain(&looks) {
        settle(&mut b, seen, 40);
    }
    views
        .iter()
        .zip(&looks)
        .zip(first)
        .map(|((&(what, ..), seen), first)| {
            let l = settle(&mut b, seen, 60);
            let (got, should) = gathered(&b, seen, &l, 1.0);
            println!("{way:?}, {what}: {got:.3} of {should:.3} ({:.2}; at first sight {first:.2})", got / should);
            (what, got, should, first)
        })
        .collect()
}

/// A room by day has its light whichever way the camera looks: with a sunlit curtain drawn, and with the sun on its
/// floor. After a look round each view gathers half to twice what it should, the views within 1.8 times of each other
/// against that; at first sight, with nothing seen before, a view that shows the window has over a third. With the sun on
/// the floor most of the light is the glow about the sun through the window, which both lights hold down on purpose
/// (`beyond_opening`): there each view has over 0.65 of the simple light's.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn no_view_of_a_room_by_day_is_dark() {
    let mut all = Vec::new();
    for (what, scene, openings) in [("a sunlit curtain", curtained as fn() -> Scene, vec![WINDOW]), ("the sun on the floor", house, vec![WINDOW])] {
        println!("{what}:");
        let simple = views_of(Way::Simple, scene, &openings, VIEWS);
        all.push((what, simple, views_of(Way::Now, scene, &openings, VIEWS)));
    }
    for (what, simple, views) in all {
        let share: Vec<f32> = views.iter().map(|v| v.1 / v.2).collect();
        if what == "the sun on the floor" {
            for (v, s) in views.iter().zip(&simple) {
                assert!(v.1 > 0.65 * s.1, "{what}, {}: {:.3} against the simple light's {:.3}", v.0, v.1, s.1);
            }
            continue;
        }
        for (v, share) in views.iter().zip(&share) {
            assert!((0.5..2.0).contains(share), "{what}, {}: {share:.2} of its light", v.0);
            assert!(v.3 > 0.33 || !v.0.contains("window") || v.0.starts_with("away"), "{what}, {}: {:.2} of its light at first sight", v.0, v.3);
        }
        let (lo, hi) = share.iter().fold((f32::MAX, 0f32), |(a, b), s| (a.min(*s), b.max(*s)));
        assert!(hi / lo < 1.8, "{what}: the views differ, {share:.2?}");
    }
}

/// A shop whose whole front is open to a bright street, seen from inside: each view has half (a third where the title
/// marks no opening there) to twice its light, and a
/// picture that is mostly the street is as bright as it should be, so the exposure does not rise for a black room and
/// the street with it. At first sight a view has over a third, but where the front is neither seen nor known.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_shop_open_to_the_street_is_not_dark() {
    let mut all = Vec::new();
    for (what, openings) in [("the front an opening of the title's", vec![FRONT]), ("the front no opening", vec![])] {
        println!("{what}:");
        views_of(Way::Simple, shop, &openings, SHOP);
        all.push((what, views_of(Way::Now, shop, &openings, SHOP)));
        for way in [Way::Simple, Way::Now] {
            let mut b = Bench::of(way, 1.0, shop());
            b.openings = openings.clone();
            for turns in [0, 1] {
                if turns > 0 {
                    SHOP.iter().for_each(|v| {
                        let seen = b.look(v.1, v.2);
                        settle(&mut b, &seen, 40);
                    });
                }
                for v in &SHOP[..2] {
                    let view = b.look(v.1, v.2);
                    let l = settle(&mut b, &view, 60);
                    let should = should(&b.scene, &view);
                    let (bright, due) = (picture(&view, &l), picture(&view, &should));
                    let inside: Vec<usize> = (0..PROBES as usize).filter(|i| view.at[*i].is_some_and(|(p, _)| p[1] > 0.3)).collect();
                    let mean = |m: &[f32]| inside.iter().map(|i| m[*i]).sum::<f32>() / inside.len() as f32;
                    println!(
                        "{way:?}, {}, {}: the shop {:.3} of {:.3} ({:.2}); the picture's brightness {bright:.4} of {due:.4} (an exposure {:.2} times too long)",
                        v.0,
                        if turns == 0 { "at first sight" } else { "after a look round" },
                        mean(&l),
                        mean(&should),
                        mean(&l) / mean(&should),
                        due / bright
                    );
                    if way == Way::Now {
                        all.last_mut().unwrap().1.push((v.0, bright, due, 1.0));
                    }
                }
            }
        }
    }
    for (what, views) in all {
        for v in views {
            let share = v.1 / v.2;
            // (Without an opening the wall opposite the front has only what the camera saw of the street through it.)
            let least = if what.contains("the title's") { 0.5 } else { 0.35 };
            assert!((least..2.0).contains(&share), "{what}, {}: {share:.2} of what it should be", v.0);
            assert!(v.3 > 0.33 || (!v.0.contains("at the front") && !what.contains("the title's")), "{what}, {}: {:.2} of its light at first sight", v.0, v.3);
        }
    }
}

/// Each probe's light, followed ray by ray.
fn should(scene: &Scene, seen: &Seen) -> Vec<f32> {
    let points = &seen.at;
    let at: Vec<usize> = (0..PROBES as usize).collect();
    std::thread::scope(|s| {
        let parts: Vec<_> = at.chunks(at.len().div_ceil(8)).map(|c| s.spawn(move || c.iter().map(|i| points[*i].map_or(0.0, |(p, n)| scene.truth(p, n, 1.0))).collect::<Vec<_>>())).collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    })
}

/// A man before a window with a sunlit curtain: the side of him the camera sees has half to 2.5 times its light (it was
/// black, the window flaring), and the picture's brightness, which the exposure goes by, is within 1.7 times.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn a_man_before_a_sunlit_window_is_no_shadow() {
    let mut last = (0.0, 0.0);
    for way in [Way::Simple, Way::Now] {
        let mut b = Bench::of(way, 1.0, with_a_man(curtained()));
        b.openings = vec![WINDOW];
        let looks = VIEWS.map(|(_, e, y)| b.look(e, y));
        let view = &looks[0];
        let due = should(&b.scene, view);
        for turns in [0, 1] {
            if turns > 0 {
                looks.iter().for_each(|seen| drop(settle(&mut b, seen, 40)));
            }
            let l = settle(&mut b, view, 60);
            let side: Vec<usize> = (0..PROBES as usize).filter(|i| view.at[*i].is_some_and(|(p, n)| n[1] < -0.5 && (-0.45..-0.35).contains(&p[1]) && p[2] < 1.85)).collect();
            assert!(side.len() >= 6, "{} probes on him", side.len());
            let mean = |of: &[f32]| side.iter().map(|i| of[*i]).sum::<f32>() / side.len() as f32;
            let (him, his, bright, right) = (mean(&l), mean(&due), picture(view, &l), picture(view, &due));
            println!("{way:?}, {}: the man {him:.3} of {his:.3} ({:.2}); the picture's brightness {bright:.4} of {right:.4} (an exposure {:.2} times too long)", if turns == 0 { "at first sight" } else { "after a look round" }, him / his, right / bright);
            last = (him / his, bright / right);
        }
    }
    assert!((0.5..2.5).contains(&last.0), "the man has {:.2} of his light", last.0);
    assert!((0.6..1.7).contains(&last.1), "the picture is {:.2} times as bright as it should be", last.1);
}

/// A quick turn (180 degrees in 12 frames) in a room looked round before: what it brings into view has, from the first
/// frame it is seen, 0.6 to 1.6 times the light it settles to.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn what_a_quick_turn_brings_into_view_has_its_light() {
    for (what, scene) in [("a sunlit curtain", curtained as fn() -> Scene), ("the sun on the floor", house)] {
        let mut b = Bench::of(Way::Now, 1.0, scene());
        b.openings = vec![WINDOW];
        for v in VIEWS {
            let seen = b.look(v.1, v.2);
            settle(&mut b, &seen, 30);
        }
        for (from, to) in [(90.0, -90.0), (-90.0, 90.0f32)] {
            let at = [3.6, 0.6, 1.6];
            let start = b.look(at, from);
            settle(&mut b, &start, 40);
            for i in 1..12 {
                let seen = b.look(at, from + (to - from) * i as f32 / 12.0);
                b.go(&seen, false);
            }
            let end = b.look(at, to);
            let mean = |m: &[f32]| m.iter().sum::<f32>() / PROBES as f32;
            let first: Vec<f32> = (0..12).map(|_| (b.go(&end, false), mean(&b.means)).1).collect();
            let settled = mean(&settle(&mut b, &end, 80));
            println!("{what}, turned to {to}: the first frames {first:.4?}, settled {settled:.4}");
            for (f, l) in first.iter().enumerate() {
                assert!((0.6..1.6).contains(&(l / settled)), "{what}, turned to {to}, frame {f}: {l:.4} against {settled:.4}");
            }
        }
    }
}
