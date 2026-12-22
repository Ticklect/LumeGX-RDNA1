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
    let (mut plain, mut ours) = (Plain::new(&response), Convolver::new(&response).expect("partitions"));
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
        Convolver::new(&response).expect("a partition").process(&input, &mut output, [1.0, 1.0]);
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
    let (mut a, mut b) = (Convolver::new(&response).expect("a"), Convolver::new(&response).expect("b"));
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
    let mut c = Convolver::new(&response).expect("partitions");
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
    let (a, b) = (Convolver::new(&response).expect("a"), Convolver::new(&response).expect("b"));
    assert!(Arc::ptr_eq(&a.response, &b.response));
    let other = Convolver::new(&a_response(2, &mut seed)).expect("other");
    assert!(!Arc::ptr_eq(&a.response, &other.response));
    let gone = Arc::downgrade(&a.response);
    drop((a, b));
    assert_eq!(gone.strong_count(), 0);
}
