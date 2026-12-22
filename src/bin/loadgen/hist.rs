//! A fixed-size latency histogram: 1024 counters (8 KB) whatever the length of the run.
//!
//! Values are whole microseconds. 0 to 63 are counted exactly; above that every power of two
//! is split into 32 equal buckets, so a bucket is at most 1/32 (3.125 %) as wide as its lower
//! bound. Storing every sample instead would cost megabytes per minute at 100,000 requests per
//! second, and those megabytes would pass through the generator's caches while it measures.
//!
//! Bucket of `v`: `shift = max(0, floor(log2 v) - 5)`, `index = shift * 32 + (v >> shift)`.
//! Examples: 63 -> 63; 64 and 65 -> 64; 127 -> 95; 128 -> 96 (128..131); 500 -> 158 (496..503).

const BUCKETS: usize = 1024;
/// Largest value recorded; larger ones are clamped. Its bucket is the last one (index 1023).
const MAX_VALUE: u64 = (1 << 36) - 1;

pub struct Hist {
    counts: [u64; BUCKETS],
    count: u64,
    sum: u64,
    min: u64,
    max: u64,
}

/// The bucket index of a value (already clamped to `MAX_VALUE`).
fn bucket(v: u64) -> usize {
    if v < 64 {
        return v as usize;
    }
    // floor(log2 v) for v >= 1 is 63 - leading_zeros.
    let shift = (63 - v.leading_zeros()) as u64 - 5;
    (shift * 32 + (v >> shift)) as usize
}

/// (lower bound, width) of a bucket: the bucket holds lower ..= lower + width - 1.
fn bounds(index: usize) -> (u64, u64) {
    if index < 64 {
        return (index as u64, 1);
    }
    let shift = (index / 32 - 1) as u64;
    (((index as u64) - shift * 32) << shift, 1 << shift)
}

impl Hist {
    pub fn new() -> Hist {
        Hist { counts: [0; BUCKETS], count: 0, sum: 0, min: u64::MAX, max: 0 }
    }

    pub fn record(&mut self, micros: u64) {
        let v = micros.min(MAX_VALUE);
        self.counts[bucket(v)] += 1;
        self.count += 1;
        self.sum += v;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    /// Adds another histogram into this one (each thread fills its own; the main thread merges).
    pub fn merge(&mut self, other: &Hist) {
        for (a, b) in self.counts.iter_mut().zip(other.counts.iter()) {
            *a += b;
        }
        self.count += other.count;
        self.sum += other.sum;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    /// The value below or at which `p` percent of the samples lie, `p` in (0, 100].
    /// Returns the upper bound of the bucket, capped at the largest value recorded, so the tool
    /// never reports a latency smaller than the true one. 0 for an empty histogram.
    pub fn percentile(&self, p: f64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let rank = ((p / 100.0 * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (index, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                let (lower, width) = bounds(index);
                return (lower + width - 1).min(self.max);
            }
        }
        self.max
    }

    pub fn mean(&self) -> u64 {
        if self.count == 0 { 0 } else { self.sum / self.count }
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    /// 0 for an empty histogram.
    pub fn min(&self) -> u64 {
        if self.count == 0 { 0 } else { self.min }
    }

    pub fn max(&self) -> u64 {
        self.max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_below_64() {
        for v in 0..64u64 {
            assert_eq!(bucket(v), v as usize);
            assert_eq!(bounds(v as usize), (v, 1));
        }
    }

    #[test]
    fn bucket_boundaries() {
        assert_eq!(bucket(63), 63);
        assert_eq!(bucket(64), 64);
        assert_eq!(bucket(65), 64);
        assert_eq!(bucket(127), 95);
        assert_eq!(bucket(128), 96);
        assert_eq!(bounds(96), (128, 4));
        assert_eq!(bucket(500), 158);
        assert_eq!(bounds(158), (496, 8));
        assert_eq!(bucket(1_000_000), 509);
        assert_eq!(bounds(509), (999_424, 16_384));
        assert_eq!(bucket(MAX_VALUE), BUCKETS - 1);
        // Every bucket's bounds map back to the same bucket.
        for i in 0..BUCKETS {
            let (lower, width) = bounds(i);
            assert_eq!(bucket(lower), i);
            assert_eq!(bucket(lower + width - 1), i);
        }
    }

    #[test]
    fn relative_error_at_most_one_32nd() {
        let mut v = 1u64;
        while v <= 10_000_000 {
            let (lower, width) = bounds(bucket(v));
            let upper = lower + width - 1;
            assert!(upper >= v && upper <= v + v / 32, "v={v} upper={upper}");
            v += 997;
        }
    }

    #[test]
    fn merge_equals_recording_everything() {
        let (mut a, mut b, mut all) = (Hist::new(), Hist::new(), Hist::new());
        for v in 0..5000u64 {
            let x = v * v % 100_003;
            if v % 3 == 0 { a.record(x) } else { b.record(x) }
            all.record(x);
        }
        a.merge(&b);
        assert_eq!(a.counts, all.counts);
        assert_eq!((a.count(), a.sum, a.min(), a.max()), (all.count(), all.sum, all.min(), all.max()));
        for p in [1.0, 50.0, 90.0, 99.0, 99.9, 100.0] {
            assert_eq!(a.percentile(p), all.percentile(p));
        }
    }

    #[test]
    fn percentiles_of_one_to_thousand() {
        let mut h = Hist::new();
        for v in 1..=1000 {
            h.record(v);
        }
        let p50 = h.percentile(50.0);
        let p99 = h.percentile(99.0);
        assert!((500..=516).contains(&p50), "p50={p50}");
        assert!((990..=1021).contains(&p99), "p99={p99}");
        assert_eq!(h.percentile(100.0), 1000);
        assert_eq!((h.count(), h.min(), h.max(), h.mean()), (1000, 1, 1000, 500));
    }

    #[test]
    fn empty_histogram_reports_zero() {
        let h = Hist::new();
        assert_eq!(h.percentile(50.0), 0);
        assert_eq!(h.percentile(100.0), 0);
        assert_eq!((h.count(), h.min(), h.max(), h.mean()), (0, 0, 0, 0));
    }
}
