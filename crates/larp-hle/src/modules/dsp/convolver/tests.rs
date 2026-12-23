use super::*;

/// The same reverb as the definition has it, a full-size transform of complex
/// doubles: what [`Convolver`] is checked against.
struct Plain {
    response: Vec<Vec<[f64; 2]>>,
    ring: Vec<Vec<[f64; 2]>>,
}

fn plain_fft(x: &mut [[f64; 2]], sign: f64) {
    let n = x.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            x.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        for k in 0..half {
            let (s, c) = (sign * std::f64::consts::PI * k as f64 / half as f64).sin_cos();
            for start in (0..n).step_by(2 * half) {
                let ([ar, ai], [br, bi]) = (x[start + k], x[start + k + half]);
                let (tr, ti) = (br * c - bi * s, br * s + bi * c);
                x[start + k] = [ar + tr, ai + ti];
                x[start + k + half] = [ar - tr, ai - ti];
            }
        }
        half *= 2;
    }
}

impl Plain {
    fn new(floats: &[f32]) -> Self {
        let response: Vec<Vec<_>> = floats
            .chunks_exact(PARTITION)
            .map(|p| p.chunks_exact(2).map(|b| [f64::from(b[0]), f64::from(b[1])]).collect())
            .collect();
        Self { ring: vec![vec![[0.0; 2]; BLOCK]; response.len()], response }
    }

    fn process(&mut self, input: &[f32], gains: [f32; 2]) -> Vec<f64> {
        let mut x: Vec<[f64; 2]> = input.iter().map(|&s| [f64::from(s), 0.0]).collect();
        x.resize(PARTITION, [0.0; 2]);
        plain_fft(&mut x, -1.0);
        x.truncate(BLOCK);
        self.ring.rotate_right(1);
        self.ring[0] = x;
        let mut sum = vec![[0.0; 2]; PARTITION];
        for (x, h) in self.ring.iter().zip(&self.response) {
            for b in 0..BLOCK {
                let ([xr, xi], [hr, hi]) = (x[b], h[b]);
                sum[b][0] += xr * hr - xi * hi;
                sum[b][1] += xr * hi + xi * hr;
            }
        }
        for b in 1..BLOCK {
            sum[PARTITION - b] = [sum[b][0], -sum[b][1]];
        }
        plain_fft(&mut sum, 1.0);
        let step = f64::from(gains[1] - gains[0]) / BLOCK as f64;
        (0..BLOCK).map(|i| sum[BLOCK + i][0] / BLOCK as f64 * (f64::from(gains[0]) + step * i as f64)).collect()
    }
}

fn noise(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*seed >> 8) as f32 / (1 << 23) as f32 - 1.0
}

fn a_response(partitions: usize, seed: &mut u32) -> Vec<f32> {
    let floats = partitions * PARTITION;
    (0..floats).map(|i| noise(seed) * (-3.0 * i as f32 / floats as f32).exp()).collect()
}

/// The largest difference from [`Plain`] over a run, against the loudest
/// sample.
fn off_by(partitions: usize, fast: bool) -> f64 {
    let mut seed = 7 + partitions as u32;
    let response = a_response(partitions, &mut seed);
    let (mut plain, mut ours) = (Plain::new(&response), Convolver::new(&response, None).expect("partitions"));
    let (mut worst, mut loudest) = (0.0f64, 0.0f64);
    let mut output = [0.0f32; BLOCK];
    for block in 0..partitions + 4 {
        let gains = [0.25 + 0.1 * (block % 5) as f32, 0.75];
        let input: [f32; BLOCK] = std::array::from_fn(|_| if block % 4 == 2 { 0.0 } else { noise(&mut seed) });
        if fast {
            ours.process(&input, &mut output, gains);
        } else {
            ours.run::<false>(&input, &mut output, gains);
        }
        for (want, &got) in plain.process(&input, gains).iter().zip(&output) {
            worst = worst.max((want - f64::from(got)).abs());
            loudest = loudest.max(want.abs());
        }
    }
    worst / loudest
}

/// Both forms (this processor's and the plain one) give the samples the
/// definition does, to within what 24-bit sound can hold.
#[test]
fn the_reverb_is_the_definitions() {
    for partitions in [1, 2, 3, 4, 5, 9, 33] {
        for fast in [true, false] {
            let off = off_by(partitions, fast);
            println!("{partitions} partitions, this processor's form {fast}: off by {off:e}");
            assert!(off < 1.0e-6, "{partitions} partitions, this processor's form {fast}: off by {off:e}");
        }
    }
}

/// Every bin of a partition reaches the samples as the definition has it.
#[test]
fn every_bin_counts() {
    let mut seed = 3;
    let input: [f32; BLOCK] = std::array::from_fn(|_| noise(&mut seed));
    let mut output = [0.0f32; BLOCK];
    for bin in 0..BLOCK {
        let mut response = vec![0.0f32; PARTITION];
        (response[2 * bin], response[2 * bin + 1]) = (0.75, -0.5);
        let want = Plain::new(&response).process(&input, [1.0, 1.0]);
        Convolver::new(&response, None).expect("a partition").process(&input, &mut output, [1.0, 1.0]);
        for (i, (want, &got)) in want.iter().zip(&output).enumerate() {
            assert!((want - f64::from(got)).abs() < 1e-6, "bin {bin}, sample {i}: {got}, want {want}");
        }
    }
}

/// Samples that are no numbers are silence, and leave nothing behind.
#[test]
fn samples_that_are_no_numbers_are_silence() {
    let mut seed = 11;
    let response = a_response(3, &mut seed);
    let good: [f32; BLOCK] = std::array::from_fn(|i| if i % 97 == 0 { 0.0 } else { noise(&mut seed) });
    let none = [f32::NAN, f32::INFINITY, f32::MIN_POSITIVE / 8.0];
    let bad: [f32; BLOCK] = std::array::from_fn(|i| if i % 97 == 0 { none[i / 97 % 3] } else { good[i] });
    let (mut a, mut b) = (Convolver::new(&response, None).expect("a"), Convolver::new(&response, None).expect("b"));
    for _ in 0..5 {
        let (mut x, mut y) = ([0.0; BLOCK], [1.0; BLOCK]);
        a.process(&good, &mut x, [1.0, 1.0]);
        b.process(&bad, &mut y, [1.0, 1.0]);
        assert_eq!(x, y);
    }
}

/// The tail goes on after the sound has stopped, then ends in exact zeros; a
/// partition of zeros is silent in between.
#[test]
fn a_tail_rings_out_and_ends() {
    let mut seed = 5;
    let mut response = a_response(4, &mut seed);
    response[PARTITION..2 * PARTITION].fill(0.0);
    let mut c = Convolver::new(&response, None).expect("partitions");
    let sound: [f32; BLOCK] = std::array::from_fn(|_| noise(&mut seed));
    let mut out = [0.0; BLOCK];
    let mut heard = Vec::new();
    for block in 0..9 {
        c.process(if block == 0 { &sound } else { &[0.0; BLOCK] }, &mut out, [1.0, 1.0]);
        heard.push(out.iter().any(|&s| s != 0.0));
    }
    assert_eq!(heard, [true, false, true, true, false, false, false, false, false]);
}

/// Streams with one response share it; it goes with the last of them.
#[test]
fn streams_share_a_response() {
    let mut seed = 23;
    let response = a_response(2, &mut seed);
    let (a, b) = (Convolver::new(&response, None).expect("a"), Convolver::new(&response, None).expect("b"));
    assert!(Arc::ptr_eq(&a.response, &b.response));
    let other = Convolver::new(&a_response(2, &mut seed), None).expect("other");
    assert!(!Arc::ptr_eq(&a.response, &other.response));
    let gone = Arc::downgrade(&a.response);
    drop((a, b));
    assert_eq!(gone.strong_count(), 0);
}

/// A pool of `threads`, which for 0 never takes anything.
fn a_pool(threads: usize) -> &'static Pool {
    Pool::start(threads)
}

/// What a stream is given over a run: noise with pauses, a speech-like sound with a fading end,
/// or steps down to numbers too small to be heard.
fn an_input(kind: usize, block: usize, seed: &mut u32) -> [f32; BLOCK] {
    std::array::from_fn(|i| {
        let t = (block * BLOCK + i) as f32 / 48_000.0;
        match kind {
            0 if block % 7 == 3 => 0.0,
            0 => noise(seed),
            1 => (t * 1_100.0).sin() * (0.6 + 0.4 * (t * 25.0).sin()) * (-6.0 * (t % 0.5)).exp() * 0.5 + noise(seed) * 1e-3,
            _ => noise(seed) * 10f32.powi(-3 * (block % 14) as i32),
        }
    })
}

/// The largest difference between two outputs, and the loudest sample.
fn compare(a: &[f32; BLOCK], b: &[f32; BLOCK], worst: &mut (f32, f32)) {
    for (a, b) in a.iter().zip(b) {
        *worst = (worst.0.max((a - b).abs()), worst.1.max(a.abs()));
    }
}

/// Computed ahead a block is the same sound as computed whole, and to the bit the same whoever
/// computed the part: a sound thread, the title's when none came, or the title's while a sound
/// thread was stuck in it for blocks on end. The first product is added last instead of first,
/// which is all the difference there is to a block computed whole.
#[test]
fn ahead_is_as_whole_whoever_computes_it() {
    let _flushed = crate::modules::audio::Flushed::new();
    let (some, none) = (a_pool(2), a_pool(0));
    let mut seed = 99;
    let mut worst = (0.0f32, 0.0f32);
    for partitions in [1, 2, 3, 8, 9, 10, 33, 94, 188] {
        for kind in 0..3 {
            let mut response = a_response(partitions, &mut seed);
            if partitions > 9 {
                response[4 * PARTITION..6 * PARTITION].fill(0.0);
            }
            let new = |pool| Convolver::new(&response, pool).expect("partitions");
            let (mut whole, mut ahead, mut own, mut stuck) = (new(None), new(Some(some)), new(Some(none)), new(Some(some)));
            let mut held: Vec<Arc<Part>> = Vec::new();
            for block in 0..partitions + 12 {
                let input = an_input(kind, block, &mut seed);
                let gains = [0.25 + 0.1 * (block % 5) as f32, 0.75];
                let mut out = [[7.0f32; BLOCK]; 4];
                let [w, a, o, s] = &mut out;
                whole.process(&input, w, gains);
                ahead.process(&input, a, gains);
                own.process(&input, o, gains);
                {
                    // Some parts are being worked at when their block comes, and go on being so.
                    let part = stuck.ahead.as_ref().map(|a| Arc::clone(&a.part)).unwrap();
                    let at_it = (block % 3 == 1).then(|| part.work.try_lock().ok()).flatten();
                    let was = at_it.is_some();
                    stuck.process(&input, s, gains);
                    drop(at_it);
                    if was {
                        assert!(!Arc::ptr_eq(&part, &stuck.ahead.as_ref().unwrap().part));
                        held.push(part);
                    }
                }
                assert!(out[1].iter().zip(&out[2]).all(|(a, b)| a.to_bits() == b.to_bits()), "{partitions} {kind} {block}");
                assert!(out[1].iter().zip(&out[3]).all(|(a, b)| a.to_bits() == b.to_bits()), "{partitions} {kind} {block}");
                assert_eq!(out[0].iter().all(|&x| x == 0.0), out[1].iter().all(|&x| x == 0.0));
                compare(&out[0], &out[1], &mut worst);
                if block % 2 == 0 {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            }
        }
    }
    println!("ahead against whole: off by {:e} at most, the loudest sample {:e}: {:e}", worst.0, worst.1, worst.0 / worst.1);
    assert!(worst.0 / worst.1 < 1e-6);
}

/// Streams that end and start again with other responses while their parts are on the way: each
/// new one starts from silence.
#[test]
fn a_stream_may_end_with_its_part_on_the_way() {
    let pool = a_pool(2);
    let mut seed = 41;
    let responses = [12, 60, 25].map(|n| a_response(n, &mut seed));
    for round in 0..200 {
        let response = &responses[round % 3];
        let (mut ahead, mut alone) =
            (Convolver::new(response, Some(pool)).unwrap(), Convolver::new(response, Some(a_pool_of_none())).unwrap());
        for block in 0..10 + round % 7 {
            let input = an_input(round % 3, block, &mut seed);
            let (mut a, mut b) = ([0.0; BLOCK], [1.0; BLOCK]);
            ahead.process(&input, &mut a, [1.0, 0.5]);
            alone.process(&input, &mut b, [1.0, 0.5]);
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "round {round} block {block}");
        }
    }
}

fn a_pool_of_none() -> &'static Pool {
    static NONE: OnceLock<&Pool> = OnceLock::new();
    NONE.get_or_init(|| a_pool(0))
}

/// Echoes on the threads the packets are decoded on, each beside one that no thread helps.
pub(crate) struct Echoes {
    streams: Vec<[Convolver; 2]>,
    blocks: usize,
    seed: u32,
}

impl Echoes {
    pub(crate) fn new(streams: usize, partitions: usize) -> Self {
        let mut seed = 77;
        let streams = (0..streams).map(|_| {
            let response = a_response(partitions, &mut seed);
            [crate::modules::sound::pool(), a_pool_of_none()].map(|pool| Convolver::new(&response, Some(pool)).unwrap())
        });
        Self { streams: streams.collect(), blocks: 0, seed: 3 }
    }

    /// The next block of each, checked.
    pub(crate) fn block(&mut self) {
        let _flushed = crate::modules::audio::Flushed::new();
        self.blocks += 1;
        let mut out = vec![[[1.0f32; BLOCK]; 2]; self.streams.len()];
        for turn in 0..2 {
            let mut seed = self.seed;
            for (stream, out) in self.streams.iter_mut().zip(&mut out) {
                stream[turn].process(&an_input(0, self.blocks, &mut seed), &mut out[turn], [0.5, 1.0]);
            }
        }
        self.seed += 1;
        for [a, b] in &out {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "block {}", self.blocks);
        }
    }
}

/// The title's thread's time for a command, whole and ahead: eight streams, a block of each every
/// 5 ms. Run with `--release -- --ignored --nocapture --test-threads=1`.
#[test]
#[ignore = "a measurement"]
fn time_of_a_command() {
    let _flushed = crate::modules::audio::Flushed::new();
    let pool = a_pool(2);
    for partitions in [1, 4, 6, 8, 10, 12, 16, 24, 47, 94, 188, 282] {
        let mut seed = 5;
        let responses: Vec<_> = (0..8).map(|_| a_response(partitions, &mut seed)).collect();
        let mut line = String::new();
        for pool in [None, Some(a_pool_of_none()), Some(pool)] {
            let mut streams: Vec<_> = responses.iter().map(|r| Convolver::new(r, pool).unwrap()).collect();
            take_parts();
            let mut times = Vec::new();
            let mut out = [0.0; BLOCK];
            for block in 0..partitions + 100 {
                for stream in &mut streams {
                    let input = an_input(0, 4 * block, &mut seed);
                    let started = Instant::now();
                    stream.process(&input, &mut out, [1.0, 1.0]);
                    if block >= partitions {
                        times.push(started.elapsed().as_nanos() as f64 / 1e3);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            times.sort_by(f64::total_cmp);
            let mean = times.iter().sum::<f64>() / times.len() as f64;
            line += &format!("  mean {mean:6.1} median {:6.1} p99 {:6.1}", times[times.len() / 2], times[times.len() * 99 / 100]);
        }
        println!("{partitions:3} partitions, us: whole | ahead, no thread | ahead: {line}{}", take_parts());
    }
}
