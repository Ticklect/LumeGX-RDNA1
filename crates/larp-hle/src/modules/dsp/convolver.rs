//! The mono reverb of the title's audio DSP: blocks of 1,024 samples convolved
//! with an impulse response the title holds as spectra, partition by partition
//! (2,048 floats each: bins 0 to 1,023, real and imaginary parts in turn).
//!
//! Per block: the samples' spectrum goes into a ring, each partition is
//! multiplied with the spectrum of the block that many back, and the sum goes
//! back to samples. Real samples need a complex transform of half the size
//! ([`fft`]); the way back is the same transform with the real and imaginary
//! parts exchanged. Written once over eight-float vectors ([`V`]) and compiled
//! twice: with AVX2 and FMA for the processors that have them, and plain.
//!
//! Of a block's sum only the first partition's product needs the block itself.
//! The others need the blocks before it, so they are summed as soon as those
//! are in, on a sound thread of the layer ([`Part`]), and the title's call has
//! two transforms and one product left. Nothing comes later for it. A part no
//! thread has finished when its block comes is computed in the title's call.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::time::Instant;

use crate::modules::sound::{InQueue, Pool};

/// Samples in one block, and bins kept of its spectrum.
pub(super) const BLOCK: usize = 1024;
/// Floats of one partition of the title's response.
pub(super) const PARTITION: usize = 2 * BLOCK;
/// The first word of a last partition that is not response.
pub(super) const MARKER: u32 = 0xFFFF_ACE1;
const LANES: usize = 8;
const HALF: usize = BLOCK / 2;
/// The inverse transform's scale, as the title's responses expect it.
const SCALE: f32 = 2.0 / PARTITION as f32;
/// Samples and bins below this are taken as 0: far under what is heard, and
/// what a fading sound would otherwise leave as subnormal numbers, slow to
/// compute with.
const SILENT: f32 = 1e-20;

/// Eight floats; the compiler makes one AVX or two SSE registers of them.
#[derive(Clone, Copy)]
#[repr(C, align(32))]
struct V([f32; LANES]);

#[inline(always)]
fn zip(a: V, b: V, f: impl Fn(f32, f32) -> f32) -> V {
    let mut r = [0.0; LANES];
    for i in 0..LANES {
        r[i] = f(a.0[i], b.0[i]);
    }
    V(r)
}

impl V {
    const ZERO: Self = Self([0.0; LANES]);

    #[inline(always)]
    fn add(self, b: Self) -> Self {
        zip(self, b, |a, b| a + b)
    }
    #[inline(always)]
    fn sub(self, b: Self) -> Self {
        zip(self, b, |a, b| a - b)
    }
    #[inline(always)]
    fn mul(self, b: Self) -> Self {
        zip(self, b, |a, b| a * b)
    }
    /// `self * b + c`, in one step with `FMA`.
    #[inline(always)]
    fn mul_add<const FMA: bool>(self, b: Self, c: Self) -> Self {
        let mut r = [0.0; LANES];
        for i in 0..LANES {
            r[i] = if FMA { self.0[i].mul_add(b.0[i], c.0[i]) } else { self.0[i] * b.0[i] + c.0[i] };
        }
        Self(r)
    }
    /// `c - self * b`, in one step with `FMA`.
    #[inline(always)]
    fn neg_mul_add<const FMA: bool>(self, b: Self, c: Self) -> Self {
        let mut r = [0.0; LANES];
        for i in 0..LANES {
            r[i] = if FMA { (-self.0[i]).mul_add(b.0[i], c.0[i]) } else { c.0[i] - self.0[i] * b.0[i] };
        }
        Self(r)
    }
    #[inline(always)]
    fn reversed(self) -> Self {
        let [a, b, c, d, e, f, g, h] = self.0;
        Self([h, g, f, e, d, c, b, a])
    }
}

/// The complex product `(ar, ai) * (br, bi)`.
#[inline(always)]
fn cmul<const FMA: bool>(ar: V, ai: V, br: V, bi: V) -> (V, V) {
    (ai.neg_mul_add::<FMA>(bi, ar.mul(br)), ai.mul_add::<FMA>(br, ar.mul(bi)))
}

/// 1,024 floats, as vectors or one by one.
#[derive(Clone)]
#[repr(C, align(32))]
struct Plane([V; BLOCK / LANES]);

impl Plane {
    const ZERO: Self = Self([V::ZERO; BLOCK / LANES]);

    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        self.0[i / LANES].0[i % LANES]
    }
    #[inline(always)]
    fn set(&mut self, i: usize, x: f32) {
        self.0[i / LANES].0[i % LANES] = x;
    }
    /// The eight floats from vector `v`'s second on, last first: the mirror of
    /// eight bins.
    #[inline(always)]
    fn mirror(&self, v: usize) -> V {
        let (a, b) = (&self.0[v].0, &self.0[v + 1].0);
        V([b[0], a[7], a[6], a[5], a[4], a[3], a[2], a[1]])
    }
    /// Puts `x` where [`Self::mirror`] reads it.
    #[inline(always)]
    fn put_mirror(&mut self, v: usize, x: V) {
        let [a, rest @ ..] = x.reversed().0;
        let [b, c, d, e, f, g, last] = rest;
        let first = self.0[v].0[0];
        self.0[v] = V([first, a, b, c, d, e, f, g]);
        self.0[v + 1].0[0] = last;
    }
}

/// Complex values, real and imaginary parts apart: bins 0 to 1,023 of a real
/// block's spectrum, or the half-size transform's work.
#[derive(Clone)]
struct Spectrum {
    re: Plane,
    im: Plane,
}

impl Spectrum {
    const ZERO: Self = Self { re: Plane::ZERO, im: Plane::ZERO };
}

impl Default for Spectrum {
    fn default() -> Self {
        Self::ZERO
    }
}

/// The factors of eight radix-4 butterflies: `w`, `w^2`, `w^3`, each real and
/// imaginary.
type Factors = [V; 6];

struct Plan {
    /// Where the first of each four outputs of the first pass comes from.
    order: [u16; BLOCK / 4],
    /// For quarters of 8, 32 and 128 values.
    radix4: [Vec<Factors>; 3],
    /// The last pass', of 512 pairs.
    last: Vec<[V; 2]>,
    /// The pass' from fours to eights.
    eighth: [[f32; 4]; 2],
    /// `-i * exp(-i pi k / 1024)`, `k` below 512: between the half-size
    /// transform and the real one.
    turn: Vec<[V; 2]>,
}

/// `exp(-2 pi i k / n)`.
fn root(k: usize, n: usize) -> [f32; 2] {
    let (sin, cos) = (-2.0 * std::f64::consts::PI * k as f64 / n as f64).sin_cos();
    [cos as f32, sin as f32]
}

fn lanes(at: usize, f: impl Fn(usize) -> f32) -> V {
    V(std::array::from_fn(|i| f(at + i)))
}

fn plan() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(|| Plan {
        order: std::array::from_fn(|i| ((4 * i) as u16).reverse_bits() >> (u16::BITS - BLOCK.trailing_zeros())),
        radix4: [8, 32, 128].map(|quarter| {
            (0..quarter)
                .step_by(LANES)
                .map(|k| std::array::from_fn(|f| lanes(k, |k| root((f / 2 + 1) * k, 4 * quarter)[f % 2])))
                .collect()
        }),
        last: (0..HALF).step_by(LANES).map(|k| [0, 1].map(|p| lanes(k, |k| root(k, BLOCK)[p]))).collect(),
        eighth: [0, 1].map(|p| std::array::from_fn(|k| root(k, 8)[p])),
        turn: (0..HALF)
            .step_by(LANES)
            // -i (c + i s) = s - i c
            .map(|k| [lanes(k, |k| root(k, PARTITION)[1]), lanes(k, |k| -root(k, PARTITION)[0])])
            .collect(),
    })
}

/// The passes of the 1,024-point transform after the first, which leaves
/// groups of four done, in the order [`Plan::order`] gives.
#[inline(always)]
fn fft<const FMA: bool>(re: &mut Plane, im: &mut Plane, plan: &Plan) {
    // Fours to eights, within one vector.
    let [wr, wi] = plan.eighth;
    for (r, i) in re.0.iter_mut().zip(&mut im.0) {
        let (a, b) = (r.0, i.0);
        for k in 0..4 {
            let tr = a[k + 4] * wr[k] - b[k + 4] * wi[k];
            let ti = a[k + 4] * wi[k] + b[k + 4] * wr[k];
            r.0[k] = a[k] + tr;
            i.0[k] = b[k] + ti;
            r.0[k + 4] = a[k] - tr;
            i.0[k + 4] = b[k] - ti;
        }
    }
    // Two radix-2 passes in one, three times: 8 to 32, 128, 512.
    for factors in &plan.radix4 {
        let q = factors.len();
        for (re, im) in re.0.chunks_exact_mut(4 * q).zip(im.0.chunks_exact_mut(4 * q)) {
            let (r01, r23) = re.split_at_mut(2 * q);
            let ((r0, r1), (r2, r3)) = (r01.split_at_mut(q), r23.split_at_mut(q));
            let (i01, i23) = im.split_at_mut(2 * q);
            let ((i0, i1), (i2, i3)) = (i01.split_at_mut(q), i23.split_at_mut(q));
            let (r0, r1, r2, r3) = (&mut r0[..q], &mut r1[..q], &mut r2[..q], &mut r3[..q]);
            let (i0, i1, i2, i3) = (&mut i0[..q], &mut i1[..q], &mut i2[..q], &mut i3[..q]);
            for k in 0..q {
                let [w1r, w1i, w2r, w2i, w3r, w3i] = factors[k];
                let (br, bi) = cmul::<FMA>(r1[k], i1[k], w2r, w2i);
                let (cr, ci) = cmul::<FMA>(r2[k], i2[k], w1r, w1i);
                let (dr, di) = cmul::<FMA>(r3[k], i3[k], w3r, w3i);
                let (s0r, s0i, s1r, s1i) = (r0[k].add(br), i0[k].add(bi), r0[k].sub(br), i0[k].sub(bi));
                let (t0r, t0i, t1r, t1i) = (cr.add(dr), ci.add(di), cr.sub(dr), ci.sub(di));
                (r0[k], i0[k]) = (s0r.add(t0r), s0i.add(t0i));
                (r2[k], i2[k]) = (s0r.sub(t0r), s0i.sub(t0i));
                // Times -i.
                (r1[k], i1[k]) = (s1r.add(t1i), s1i.sub(t1r));
                (r3[k], i3[k]) = (s1r.sub(t1i), s1i.add(t1r));
            }
        }
    }
    let ((r0, r1), (i0, i1)) = (re.0.split_at_mut(HALF / LANES), im.0.split_at_mut(HALF / LANES));
    for ((((r0, r1), i0), i1), &[wr, wi]) in r0.iter_mut().zip(r1).zip(i0).zip(i1).zip(&plan.last) {
        let (tr, ti) = cmul::<FMA>(*r1, *i1, wr, wi);
        (*r1, *i1) = (r0.sub(tr), i0.sub(ti));
        (*r0, *i0) = (r0.add(tr), i0.add(ti));
    }
}

/// The spectrum of `samples` followed by as many zeros.
#[inline(always)]
fn forward<const FMA: bool>(samples: &[f32; BLOCK], out: &mut Spectrum, plan: &Plan) {
    // Samples in pairs as complex values; the first radix-4 pass, whose
    // second and fourth inputs are of the zeros.
    for (g, &j) in plan.order.iter().enumerate() {
        let j = 2 * (j as usize % (BLOCK / 4));
        let (ar, ai, cr, ci) = (samples[j], samples[j + 1], samples[j + HALF], samples[j + HALF + 1]);
        let (v, i) = (4 * g / LANES, 4 * g % LANES);
        out.re.0[v].0[i..i + 4].copy_from_slice(&[ar + cr, ar + ci, ar - cr, ar - ci]);
        out.im.0[v].0[i..i + 4].copy_from_slice(&[ai + ci, ai - cr, ai - ci, ai + cr]);
    }
    fft::<FMA>(&mut out.re, &mut out.im, plan);
    // To the real samples' spectrum: bins k and 1,024 - k from the same two.
    let (re, im) = (&mut out.re, &mut out.im);
    let (r0, i0) = (re.at(0), im.at(0));
    re.set(0, r0 + i0);
    im.set(0, 0.0);
    im.set(HALF, -im.at(HALF));
    for k in 1..LANES {
        let n = BLOCK - k;
        let (ar, ai, br, bi) = (re.at(k), im.at(k), re.at(n), im.at(n));
        let (er, ei, dr, di) = (0.5 * (ar + br), 0.5 * (ai - bi), 0.5 * (ar - br), 0.5 * (ai + bi));
        let [tr, ti] = plan.turn[0].map(|t| t.0[k]);
        let (pr, pi) = (tr * dr - ti * di, tr * di + ti * dr);
        re.set(k, er + pr);
        im.set(k, ei + pi);
        re.set(n, er - pr);
        im.set(n, pi - ei);
    }
    let half = V([0.5; LANES]);
    for v in 1..HALF / LANES {
        let n = BLOCK / LANES - 1 - v;
        let (ar, ai, br, bi) = (re.0[v], im.0[v], re.mirror(n), im.mirror(n));
        let (er, ei) = (half.mul(ar.add(br)), half.mul(ai.sub(bi)));
        let (dr, di) = (half.mul(ar.sub(br)), half.mul(ai.add(bi)));
        let [tr, ti] = plan.turn[v];
        let (pr, pi) = cmul::<FMA>(dr, di, tr, ti);
        (re.0[v], im.0[v]) = (er.add(pr), ei.add(pi));
        re.put_mirror(n, er.sub(pr));
        im.put_mirror(n, pi.sub(ei));
    }
}

/// The samples of spectrum `sum` (not scaled), in pairs as the complex values
/// of `out`. `sum` is used up.
#[inline(always)]
fn inverse<const FMA: bool>(sum: &mut Spectrum, out: &mut Spectrum, plan: &Plan) {
    let (re, im) = (&mut sum.re, &mut sum.im);
    // Bin 1,024 is 0, and of bin 0 the real part counts.
    im.set(0, re.at(0));
    re.set(HALF, 2.0 * re.at(HALF));
    im.set(HALF, -2.0 * im.at(HALF));
    for k in 1..LANES {
        let n = BLOCK - k;
        let (ar, ai, br, bi) = (re.at(k), im.at(k), re.at(n), im.at(n));
        let (er, ei, dr, di) = (ar + br, ai - bi, ar - br, ai + bi);
        let [tr, ti] = plan.turn[0].map(|t| t.0[k]);
        let (pr, pi) = (tr * dr + ti * di, tr * di - ti * dr);
        re.set(k, er + pr);
        im.set(k, ei + pi);
        re.set(n, er - pr);
        im.set(n, pi - ei);
    }
    for v in 1..HALF / LANES {
        let n = BLOCK / LANES - 1 - v;
        let (ar, ai, br, bi) = (re.0[v], im.0[v], re.mirror(n), im.mirror(n));
        let (er, ei, dr, di) = (ar.add(br), ai.sub(bi), ar.sub(br), ai.add(bi));
        let [tr, ti] = plan.turn[v];
        let pr = di.mul_add::<FMA>(ti, dr.mul(tr));
        let pi = dr.neg_mul_add::<FMA>(ti, di.mul(tr));
        (re.0[v], im.0[v]) = (er.add(pr), ei.add(pi));
        re.put_mirror(n, er.sub(pr));
        im.put_mirror(n, pi.sub(ei));
    }
    // The way back: real and imaginary parts exchanged, in and out.
    for (g, &j) in plan.order.iter().enumerate() {
        let j = j as usize % (BLOCK / 4);
        let [a, c, b, d] = [0, BLOCK / 4, HALF, HALF + BLOCK / 4].map(|o| (im.at(j + o), re.at(j + o)));
        let (s0, s1) = ((a.0 + b.0, a.1 + b.1), (a.0 - b.0, a.1 - b.1));
        let (t0, t1) = ((c.0 + d.0, c.1 + d.1), (c.0 - d.0, c.1 - d.1));
        let (v, i) = (4 * g / LANES, 4 * g % LANES);
        out.im.0[v].0[i..i + 4].copy_from_slice(&[s0.0 + t0.0, s1.0 + t1.1, s0.0 - t0.0, s1.0 - t1.1]);
        out.re.0[v].0[i..i + 4].copy_from_slice(&[s0.1 + t0.1, s1.1 - t1.0, s0.1 - t0.1, s1.1 + t1.0]);
    }
    fft::<FMA>(&mut out.im, &mut out.re, plan);
}

/// Adds the products of `N` pairs of spectra to `sum`: several at once, so the
/// sums stay in registers between them.
#[inline(always)]
fn add_products<const FMA: bool, const N: usize>(sum: &mut Spectrum, pairs: [(&Spectrum, &Spectrum); N]) {
    for v in 0..BLOCK / LANES {
        let (mut r, mut i) = (sum.re.0[v], sum.im.0[v]);
        for (x, h) in pairs {
            let (xr, xi, hr, hi) = (x.re.0[v], x.im.0[v], h.re.0[v], h.im.0[v]);
            r = xi.neg_mul_add::<FMA>(hi, xr.mul_add::<FMA>(hr, r));
            i = xi.mul_add::<FMA>(hr, xr.mul_add::<FMA>(hi, i));
        }
        (sum.re.0[v], sum.im.0[v]) = (r, i);
    }
}

/// An impulse response's partitions; `None` for one of zeros.
struct Response(Vec<Option<Box<Spectrum>>>);

impl Response {
    /// The response of the title's `floats`, or the one of a live stream that
    /// has the same: the title gives each channel of a reverb its own stream.
    fn of(floats: &[f32]) -> Option<Arc<Self>> {
        static LIVE: Mutex<Vec<Weak<Response>>> = Mutex::new(Vec::new());
        let mut count = floats.len() / PARTITION;
        if count > 0 && floats[(count - 1) * PARTITION].to_bits() == MARKER {
            count -= 1;
        }
        if count == 0 {
            return None;
        }
        let parts = floats.chunks_exact(PARTITION).take(count).map(|part| {
            let mut s = Box::new(Spectrum::ZERO);
            let mut heard = false;
            for (b, bin) in part.as_chunks::<2>().0.iter().enumerate() {
                let [re, im] = bin.map(clean);
                heard |= re != 0.0 || im != 0.0;
                s.re.set(b, re);
                s.im.set(b, im);
            }
            heard.then_some(s)
        });
        let new = Self(parts.collect());
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|w| w.strong_count() > 0);
        if let Some(same) = live.iter().filter_map(Weak::upgrade).find(|r| r.same_as(&new)) {
            return Some(same);
        }
        let new = Arc::new(new);
        live.push(Arc::downgrade(&new));
        Some(new)
    }

    fn same_as(&self, other: &Self) -> bool {
        let same = |a: &Plane, b: &Plane| a.0.iter().zip(&b.0).all(|(a, b)| a.0 == b.0);
        self.0.len() == other.0.len()
            && self.0.iter().zip(&other.0).all(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => same(&a.re, &b.re) && same(&a.im, &b.im),
                (None, None) => true,
                _ => false,
            })
    }
}

/// `x`, or 0 where it is not a number, is infinite or is too small to matter.
/// (One sample that is not a number would break the sound for the whole length
/// of the response.)
#[inline(always)]
fn clean(x: f32) -> f32 {
    if x.abs() >= SILENT && x.abs() <= f32::MAX { x } else { 0.0 }
}

/// The products of `pairs`, spectra of blocks with the partitions they meet, summed in `sum`.
#[inline(always)]
fn sum_of<const FMA: bool>(sum: &mut Spectrum, pairs: &[Pair], response: &Response) {
    fn of<'a>((x, p): &'a Pair, response: &'a Response) -> Option<(&'a Spectrum, &'a Spectrum)> {
        response.0[*p as usize].as_deref().map(|h| (&**x, h))
    }
    *sum = Spectrum::ZERO;
    let (fours, rest) = pairs.as_chunks::<4>();
    for four in fours {
        if let [Some(a), Some(b), Some(c), Some(d)] = four.each_ref().map(|pair| of(pair, response)) {
            add_products::<FMA, 4>(sum, [a, b, c, d]);
        }
    }
    for pair in rest.iter().filter_map(|pair| of(pair, response)) {
        add_products::<FMA, 1>(sum, [pair]);
    }
}

/// Whether this processor has what the fast form needs.
#[inline]
fn fast() -> bool {
    #[cfg(target_arch = "x86_64")]
    return is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// A block's spectrum and the number of the partition it is multiplied with.
type Pair = (Arc<Spectrum>, u32);

/// With fewer products than this a part stays with the title's thread: to queue it would take as
/// long.
const WORTH: usize = 8;

/// All of a block's sum but the first partition's product, for a sound thread to compute before
/// the block comes. It holds what it is made of, so the stream may go on or end meanwhile.
#[derive(Default)]
pub(crate) struct Part {
    queued: InQueue,
    /// Held while it is computed, and tried, never waited for: the title's thread that finds a
    /// sound thread at it computes the part from the stream's own ring in a new one.
    work: Mutex<Work>,
}

#[derive(Default)]
struct Work {
    /// `None` in a part never filled.
    response: Option<Arc<Response>>,
    /// The products still to be summed; none when `sum` holds them.
    pairs: Vec<Pair>,
    /// Whether `sum` is or will be of any sound.
    any: bool,
    sum: Box<Spectrum>,
}

impl Work {
    /// Makes it the part of the block at `head` of the ring.
    #[inline(always)]
    fn fill(&mut self, head: usize, ring: &[Arc<Spectrum>], heard: &[bool], response: &Arc<Response>) {
        if self.response.is_none() {
            self.response = Some(Arc::clone(response));
        }
        self.pairs.clear();
        pairs_of(&mut self.pairs, 1, head, ring, heard, response);
        self.any = !self.pairs.is_empty();
    }

    /// Sums what is left; true if anything was.
    #[inline(always)]
    fn sum_up<const FMA: bool>(&mut self) -> bool {
        let Some(response) = self.response.as_ref().filter(|_| !self.pairs.is_empty()) else {
            return false;
        };
        sum_of::<FMA>(&mut self.sum, &self.pairs, response);
        self.pairs.clear();
        true
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    fn sum_up_avx2(&mut self) -> bool {
        self.sum_up::<true>()
    }
}

/// Parts computed by sound threads and the nanoseconds they took, those computed by the title's
/// thread and theirs, the ones among these that had been handed over and were not done in time,
/// and of those the ones a sound thread was at; since the last [`take_parts`].
static PARTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn count(i: usize, n: u64) {
    PARTS[i].fetch_add(n, Ordering::Relaxed);
}

/// The counts since the last call, for the sound's line in the log.
pub(crate) fn take_parts() -> String {
    let [theirs, theirs_ns, own, own_ns, late, late_at] = std::array::from_fn(|i| PARTS[i].swap(0, Ordering::Relaxed));
    format!(
        "; echo parts {theirs} by sound threads in {:.0} ms, {own} by the mixer thread in {:.0} ms, sound thread late {late} ({late_at} at work)",
        theirs_ns as f64 / 1e6,
        own_ns as f64 / 1e6
    )
}

impl Part {
    /// On a sound thread: computes it, unless the title's thread has or is about to.
    pub(crate) fn work(&self) {
        self.queued.leave();
        let Ok(mut work) = self.work.try_lock() else {
            return;
        };
        let started = Instant::now();
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the processor has both.
        let done = if fast() { unsafe { work.sum_up_avx2() } } else { work.sum_up::<false>() };
        #[cfg(not(target_arch = "x86_64"))]
        let done = work.sum_up::<false>();
        if done {
            count(0, 1);
            count(1, started.elapsed().as_nanos() as u64);
        }
    }

    /// `None` while a sound thread is at it.
    fn free(&self) -> Option<MutexGuard<'_, Work>> {
        match self.work.try_lock() {
            Ok(work) => Some(work),
            // (A thread that failed at it: as one that never ends.)
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn none() -> Part {
        Part::default()
    }
}

/// What a stream computes ahead.
struct Ahead {
    pool: &'static Pool,
    /// The next block's.
    part: Arc<Part>,
    /// It is with the pool.
    handed: bool,
}

/// One stream's reverb.
pub(super) struct Convolver {
    response: Arc<Response>,
    /// The last blocks' spectra, as many as the response has partitions, and
    /// whether each has any sound.
    ring: Vec<Arc<Spectrum>>,
    heard: Vec<bool>,
    head: usize,
    sum: Box<Spectrum>,
    out: Box<Spectrum>,
    /// This block's (spectrum, partition) pairs with sound in both.
    pairs: Vec<Pair>,
    ahead: Option<Ahead>,
}

impl Convolver {
    /// For the title's response `floats`; `None` if it has no partition. With
    /// a `pool` its threads compute ahead what they can.
    pub(super) fn new(floats: &[f32], pool: Option<&'static Pool>) -> Option<Self> {
        let response = Response::of(floats)?;
        let count = response.0.len();
        Some(Self {
            response,
            ring: (0..count).map(|_| Arc::default()).collect(),
            heard: vec![false; count],
            head: 0,
            sum: Box::default(),
            out: Box::default(),
            pairs: Vec::with_capacity(count),
            ahead: pool.map(|pool| Ahead { pool, part: Arc::default(), handed: false }),
        })
    }

    /// Whether no partition of the response sounds: the reverb is then +0.0 whatever goes in. For
    /// the stream's start; the audible path does not ask.
    pub(super) fn silent(&self) -> bool {
        self.response.0.iter().all(Option::is_none)
    }

    /// Partitions of the response.
    pub(super) fn partitions(&self) -> usize {
        self.response.0.len()
    }

    /// The reverb of the next block, its gain going from `gains[0]` to
    /// `gains[1]`.
    pub(super) fn process(&mut self, input: &[f32; BLOCK], output: &mut [f32; BLOCK], gains: [f32; 2]) {
        #[cfg(target_arch = "x86_64")]
        if fast() {
            // SAFETY: the processor has both.
            return unsafe { self.process_avx2(input, output, gains) };
        }
        self.run::<false>(input, output, gains);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    fn process_avx2(&mut self, input: &[f32; BLOCK], output: &mut [f32; BLOCK], gains: [f32; 2]) {
        self.run::<true>(input, output, gains);
    }

    #[inline(always)]
    fn run<const FMA: bool>(&mut self, input: &[f32; BLOCK], output: &mut [f32; BLOCK], gains: [f32; 2]) {
        let plan = plan();
        let mut samples = [0.0f32; BLOCK];
        let mut any = 0u32;
        for (s, &x) in samples.iter_mut().zip(input) {
            *s = clean(x);
            any |= s.to_bits();
        }
        let (head, count) = (self.head, self.ring.len());
        self.head = if head + 1 == count { 0 } else { head + 1 };
        self.heard[head] = any != 0;
        if any != 0 {
            let slot = &mut self.ring[head];
            // (A sound thread stuck in an old part may hold the spectrum still.)
            if Arc::get_mut(slot).is_none() {
                *slot = Arc::new(Spectrum::ZERO);
            }
            if let Some(slot) = Arc::get_mut(slot) {
                forward::<FMA>(&samples, slot, plan);
            }
        }
        if self.ahead.is_some() {
            self.finish_part::<FMA>(head, output, gains, plan);
            return;
        }
        // Partition p with the block p back.
        self.pairs.clear();
        pairs_of(&mut self.pairs, 0, head, &self.ring, &self.heard, &self.response);
        if self.pairs.is_empty() {
            output.fill(0.0);
            return;
        }
        sum_of::<FMA>(&mut self.sum, &self.pairs, &self.response);
        self.pairs.clear();
        sound::<FMA>(&mut self.sum, &mut self.out, output, gains, plan);
    }

    /// The block at `head` of the ring from the part computed ahead, which then goes to the pool
    /// for the next block.
    #[inline(always)]
    fn finish_part<const FMA: bool>(&mut self, head: usize, output: &mut [f32; BLOCK], gains: [f32; 2], plan: &Plan) {
        let Some(ahead) = &mut self.ahead else {
            return;
        };
        let part = Arc::clone(&ahead.part);
        let new;
        let (part, mut work, at_work) = match part.free() {
            Some(work) => (&part, work, false),
            // A sound thread is in the middle of it: from the start, in a new one, which no other
            // thread knows.
            None => {
                new = Arc::<Part>::default();
                ahead.part = Arc::clone(&new);
                let mut work = new.work.lock().unwrap_or_else(|e| e.into_inner());
                work.fill(head, &self.ring, &self.heard, &self.response);
                (&new, work, true)
            }
        };
        let handed = std::mem::take(&mut ahead.handed);
        let started = Instant::now();
        if work.sum_up::<FMA>() {
            count(2, 1);
            count(3, started.elapsed().as_nanos() as u64);
            count(4, u64::from(handed));
            count(5, u64::from(handed && at_work));
        }
        let Work { any, sum, .. } = &mut *work;
        if self.heard[head]
            && let Some(first) = &self.response.0[0]
        {
            if !*any {
                **sum = Spectrum::ZERO;
            }
            *any = true;
            add_products::<FMA, 1>(sum, [(&self.ring[head], first)]);
        }
        if *any {
            sound::<FMA>(sum, &mut self.out, output, gains, plan);
        } else {
            output.fill(0.0);
        }
        work.fill(self.head, &self.ring, &self.heard, &self.response);
        let worth = work.pairs.len() >= WORTH;
        drop(work);
        if worth {
            ahead.handed = !part.queued.enter() || ahead.pool.echo(part);
            if !ahead.handed {
                part.queued.leave();
            }
        }
    }
}

/// The pairs with sound in both for the block at `head` of the ring, from partition `first` on:
/// partition p with the block p back.
#[inline(always)]
fn pairs_of(pairs: &mut Vec<Pair>, first: usize, head: usize, ring: &[Arc<Spectrum>], heard: &[bool], response: &Response) {
    for (p, r) in (0..=head).rev().chain((head + 1..ring.len()).rev()).enumerate().skip(first) {
        if heard[r] && response.0[p].is_some() {
            pairs.push((Arc::clone(&ring[r]), p as u32));
        }
    }
}

/// The samples of `sum`, which is used up, with the gain going from `gains[0]` to `gains[1]`.
#[inline(always)]
fn sound<const FMA: bool>(sum: &mut Spectrum, out: &mut Spectrum, output: &mut [f32; BLOCK], gains: [f32; 2], plan: &Plan) {
    inverse::<FMA>(sum, out, plan);
    // The second half of the samples is the block.
    let step = (gains[1] - gains[0]) / BLOCK as f32;
    let gain = |i: usize| (gains[0] + step * i as f32) * SCALE;
    for (j, pair) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        *pair = [out.re.at(HALF + j) * gain(2 * j), out.im.at(HALF + j) * gain(2 * j + 1)];
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::Echoes;
