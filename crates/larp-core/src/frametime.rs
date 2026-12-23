//! Frame-time accounting: the one set of definitions every fps, percentile
//! and low in the layer is computed with, so a log line, the overlay and an
//! offline tool cannot quietly mean different things by the same words.
//!
//! Three clocks exist and are never pooled (see the measurement protocol):
//! title frames (the only stream lows are claimed on), shown/generated
//! pictures (pacing only) and display flips (not measured). Nothing here
//! knows which clock a sample came from; callers label their stream and
//! never mix samples from two of them in one call.
//!
//! Definitions, fixed:
//! * Percentile is nearest-rank: rank = ceil(p/100 * n), 1-based, over the
//!   sorted samples. (The old `round((n-1) * p)` index understated p99 at
//!   window sizes: at n=80 it picked the second-worst frame, where
//!   nearest-rank picks the worst, which is what p99 of 80 samples is.)
//! * A 1% / 0.1% low is the inverted mean of the slowest
//!   k = ceil(n * 0.01) / ceil(n * 0.001) frames, reported with its k.
//!   `1000 / p99` is a different number (the percentile low) and is never
//!   substituted for it.
//! * A low is only as real as its k: k=1 is the longest frame wearing a
//!   low's name. [`claim`] says what a sample size can support; a p99/1%
//!   claim wants n >= 3000 and a p99.9/0.1% claim n >= 30000, pooled over
//!   the whole capture, never averaged over report windows.

/// What a pooled sample of `n` title intervals can support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Screening only: print the figures with n/k, claim nothing.
    Screening,
    /// p99 and the 1% low may be claimed (n >= 3000).
    P99,
    /// p99.9 and the 0.1% low may be claimed (n >= 30000).
    P999,
}

pub fn claim(n: usize) -> Claim {
    if n >= 30_000 {
        Claim::P999
    } else if n >= 3_000 {
        Claim::P99
    } else {
        Claim::Screening
    }
}

/// Nearest-rank percentile of sorted samples, `permille` in 1..=1000
/// (500 = median, 990 = p99, 999 = p99.9). `None` for no samples.
pub fn percentile_sorted<T: Copy>(sorted: &[T], permille: u32) -> Option<T> {
    percentile_sorted_frac(sorted, u64::from(permille.clamp(1, 1000)), 1000)
}

/// Nearest-rank percentile of sorted samples at the fraction `num / den`
/// (1/2 = median, 99/100 = p99). The one rank definition; the permille
/// form above and `crate::diag` both delegate here.
pub fn percentile_sorted_frac<T: Copy>(sorted: &[T], num: u64, den: u64) -> Option<T> {
    if sorted.is_empty() || den == 0 {
        return None;
    }
    // rank = ceil(num * n / den), 1-based, in integers so that
    // p99.9 of exactly 1000 samples is rank 999, not 1000 by float error.
    let n = sorted.len() as u128;
    let rank = (u128::from(num) * n).div_ceil(u128::from(den)).clamp(1, n);
    Some(sorted[rank as usize - 1])
}

/// The slowest-k low of sorted microsecond intervals: the inverted mean
/// of the slowest `ceil(n * num / den)` frames, as (fps, k, mean_ms).
/// `low(sorted, 1, 100)` is the 1% low, `low(sorted, 1, 1000)` the 0.1%.
pub fn worst_low_sorted(sorted_us: &[u32], num: u64, den: u64) -> Option<(f64, usize, f64)> {
    if sorted_us.is_empty() || den == 0 {
        return None;
    }
    let n = sorted_us.len() as u128;
    let k = (n * u128::from(num)).div_ceil(u128::from(den)).clamp(1, n) as usize;
    let mean_us = sorted_us[sorted_us.len() - k..]
        .iter()
        .map(|&t| f64::from(t))
        .sum::<f64>()
        / k as f64;
    if mean_us <= 0.0 {
        return None;
    }
    Some((1e6 / mean_us, k, mean_us / 1e3))
}

/// A pooled summary of one stream's intervals (microseconds). The caller
/// owns the label: title, shown or flip. Pool the whole capture; never
/// average two summaries' percentiles.
#[derive(Debug, Clone, Copy)]
pub struct Summary {
    pub n: usize,
    pub mean_ms: f64,
    /// 1000 / mean_ms: the average rate of this stream, nothing more.
    pub mean_fps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub p999_ms: f64,
    pub max_ms: f64,
    pub over_50ms: usize,
    /// (fps, k) worst-1% and worst-0.1% lows.
    pub low1: (f64, usize),
    pub low01: (f64, usize),
    /// 1000 / p99, kept apart from `low1` on purpose.
    pub percentile_low1_fps: f64,
    pub claim: Claim,
}

pub fn summarise(intervals_us: &[u32]) -> Option<Summary> {
    let mut sorted: Vec<u32> = intervals_us.iter().copied().filter(|&t| t > 0).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_unstable();
    let n = sorted.len();
    let mean_ms = sorted.iter().map(|&t| f64::from(t)).sum::<f64>() / n as f64 / 1e3;
    let at = |permille| f64::from(percentile_sorted(&sorted, permille).unwrap_or(0)) / 1e3;
    let (p99_ms, low1, low01) = (
        at(990),
        worst_low_sorted(&sorted, 1, 100).map_or((0.0, 0), |(fps, k, _)| (fps, k)),
        worst_low_sorted(&sorted, 1, 1000).map_or((0.0, 0), |(fps, k, _)| (fps, k)),
    );
    Some(Summary {
        n,
        mean_ms,
        mean_fps: if mean_ms > 0.0 { 1000.0 / mean_ms } else { 0.0 },
        p50_ms: at(500),
        p95_ms: at(950),
        p99_ms,
        p999_ms: at(999),
        max_ms: f64::from(*sorted.last().unwrap_or(&0)) / 1e3,
        over_50ms: sorted.iter().filter(|&&t| t > 50_000).count(),
        low1,
        low01,
        percentile_low1_fps: if p99_ms > 0.0 { 1000.0 / p99_ms } else { 0.0 },
        claim: claim(n),
    })
}

/// The rate over the last `window_ms` of intervals (milliseconds, newest
/// first), as (fps, mean_ms), or `None` with no interval. The interval
/// that crosses the window's far edge counts only for the part inside it:
/// counting it whole (the old overlay sum) stretches the window by half a
/// frame on average and understates the rate by that share — about 3% at
/// 16 fps over a one-second window, exactly where the figure is read most.
/// With less than a window of history the rate is over what there is.
pub fn rate_over_window<'a>(
    newest_first_ms: impl IntoIterator<Item = &'a f32>,
    window_ms: f32,
) -> Option<(f32, f32)> {
    let (mut frames, mut covered) = (0.0f32, 0.0f32);
    for &ms in newest_first_ms {
        if !(ms > 0.0) {
            continue;
        }
        if covered + ms >= window_ms {
            frames += (window_ms - covered) / ms;
            covered = window_ms;
            break;
        }
        frames += 1.0;
        covered += ms;
    }
    (frames > 0.0 && covered > 0.0).then(|| (frames * 1000.0 / covered, covered / frames))
}

/// A fixed log-bucket histogram of durations (GPU ticks, microseconds —
/// the unit is the caller's), for per-pass distributions where keeping
/// every stretch would cost more than the timing does. Bucket `i` holds
/// values in `[2^(i/2), 2^((i+1)/2))` of the unit, so a percentile read
/// from it is the bucket's upper edge: within a factor of sqrt(2) above
/// the true value, and labelled approximate wherever it is printed.
/// The mean stays exact ([`Hist::total`] / [`Hist::count`]).
#[derive(Debug, Clone)]
pub struct Hist {
    buckets: [u64; 128],
    pub count: u64,
    pub total: u128,
    pub longest: u64,
}

impl Default for Hist {
    fn default() -> Self {
        Hist {
            buckets: [0; 128],
            count: 0,
            total: 0,
            longest: 0,
        }
    }
}

impl Hist {
    pub fn add(&mut self, value: u64) {
        self.count += 1;
        self.total += u128::from(value);
        self.longest = self.longest.max(value);
        // floor(log2(value) * 2). The half-step is sqrt(2), not 1.5;
        // e.g. 47 belongs above 32*sqrt(2). Full u64 range fits 128 bins.
        let bucket = if value == 0 {
            0
        } else {
            let bits = 63 - value.leading_zeros() as usize;
            let wide = u128::from(value);
            let half = usize::from(wide * wide >= 1u128 << (2 * bits + 1));
            (bits * 2 + half).min(self.buckets.len() - 1)
        };
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
    }

    pub fn mean(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.total as f64 / self.count as f64
        }
    }

    /// The approximate nearest-rank percentile: the upper edge of the
    /// bucket the rank falls in (see the type's note). `permille` as in
    /// [`percentile_sorted`].
    pub fn percentile(&self, permille: u32) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let rank = (u128::from(permille.clamp(1, 1000)) * u128::from(self.count)).div_ceil(1000) as u64;
        let mut seen = 0u64;
        for (i, &in_bucket) in self.buckets.iter().enumerate() {
            seen += in_bucket;
            if seen >= rank {
                // Upper edge of bucket i: 2^((i+1)/2); bucket 0 is [0, sqrt(2)).
                return Some(2f64.powf((i as f64 + 1.0) / 2.0).min(self.longest as f64));
            }
        }
        Some(self.longest as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_is_nearest_rank_not_the_old_round_index() {
        let sorted: Vec<u32> = (1..=80).collect();
        // p99 of 80: rank ceil(0.99*80) = 80, the worst. The old
        // round((n-1)*0.99) index gave the second-worst (79).
        assert_eq!(percentile_sorted(&sorted, 990), Some(80));
        assert_eq!(percentile_sorted(&sorted, 950), Some(76));
        assert_eq!(percentile_sorted(&sorted, 500), Some(40));
        let thousand: Vec<u32> = (1..=1000).collect();
        assert_eq!(percentile_sorted(&thousand, 999), Some(999));
        assert_eq!(percentile_sorted(&thousand, 990), Some(990));
        assert_eq!(percentile_sorted::<u32>(&[], 990), None);
    }

    #[test]
    fn worst_low_inverts_the_mean_of_the_slowest_k() {
        // 1000 frames: 990 at 10 ms, 10 at 100 ms. 1% low: k=10, mean
        // 100 ms, 10 fps. 1000/p99 is 100 fps (p99 = 10 ms) — a different
        // number, which is the point of keeping them apart.
        let mut intervals = vec![10_000u32; 990];
        intervals.extend([100_000u32; 10]);
        let s = summarise(&intervals).expect("samples");
        assert_eq!(s.low1, (10.0, 10));
        assert_eq!(s.low01, (10.0, 1));
        assert_eq!(s.percentile_low1_fps, 100.0);
        assert_eq!(s.claim, Claim::Screening);
    }

    #[test]
    fn claim_thresholds_match_the_protocol() {
        assert_eq!(claim(2_999), Claim::Screening);
        assert_eq!(claim(3_000), Claim::P99);
        assert_eq!(claim(29_999), Claim::P99);
        assert_eq!(claim(30_000), Claim::P999);
    }

    #[test]
    fn rate_over_window_does_not_stretch_by_the_crossing_frame() {
        // Steady 62.5 ms frames (16 fps): 16 intervals cover exactly the
        // second; the 17th must not dilute the rate to 17/1062.5.
        let intervals = [62.5f32; 40];
        let (fps, mean) = rate_over_window(intervals.iter(), 1000.0).expect("rate");
        assert!((fps - 16.0).abs() < 0.01, "{fps}");
        assert!((mean - 62.5).abs() < 0.01, "{mean}");
        // One long frame crossing the edge counts for its inside part.
        let (fps, _) = rate_over_window([500.0f32, 2000.0].iter(), 1000.0).expect("rate");
        assert!((fps - 1.25).abs() < 0.01, "{fps}");
        assert_eq!(rate_over_window([].iter(), 1000.0), None);
    }

    #[test]
    fn hist_percentiles_bracket_the_true_value() {
        let mut hist = Hist::default();
        for _ in 0..990 {
            hist.add(1_000);
        }
        for _ in 0..10 {
            hist.add(100_000);
        }
        assert_eq!(hist.count, 1000);
        assert!((hist.mean() - 1990.0).abs() < 0.01);
        // p50's bucket upper edge: within sqrt(2) above the true 1000.
        let p50 = hist.percentile(500).expect("p50");
        assert!((1000.0..=1415.0).contains(&p50), "{p50}");
        // p99 rank 990 is still a 1000; p99.9 rank 999 is a 100000.
        assert!(hist.percentile(990).expect("p99") <= 1415.0);
        let p999 = hist.percentile(999).expect("p999");
        assert!((100_000.0..=141_500.0).contains(&p999), "{p999}");
        assert_eq!(Hist::default().percentile(500), None);
    }
    #[test]
    fn percentile_edges_never_understate_the_sample() {
        for input in (1..=2048u64).chain([0, 47, 1u64 << 55, u64::MAX]) {
            let mut h = Hist::default();
            h.add(input);
            let edge = h.percentile(999).unwrap();
            assert!(edge >= input as f64 && edge <= input as f64 * 2f64.sqrt());
        }
        let a = [1, 2, 3];
        assert_eq!(percentile_sorted_frac(&a, u64::MAX, u64::MAX), Some(3));
        assert_eq!(worst_low_sorted(&a, u64::MAX, u64::MAX).unwrap().1, 3);
    }

}
