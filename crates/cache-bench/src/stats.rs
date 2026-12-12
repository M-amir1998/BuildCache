//! Percentiles, spreads and a seeded payload generator.

use serde::Serialize;

/// Latency distribution of one trial. Percentiles use the nearest-rank
/// method. p99 is omitted below 100 samples, where it would only restate
/// the maximum.
#[derive(Debug, Clone, Serialize)]
pub struct Dist {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p99: Option<f64>,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
}

pub fn dist(samples: &[f64]) -> Option<Dist> {
    if samples.is_empty() {
        return None;
    }
    let mut v = samples.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = |p: f64| {
        let idx = ((p / 100.0) * v.len() as f64).ceil() as usize;
        v[idx.clamp(1, v.len()) - 1]
    };
    Some(Dist {
        n: v.len(),
        p50: rank(50.0),
        p95: rank(95.0),
        p99: (v.len() >= 100).then(|| rank(99.0)),
        mean: v.iter().sum::<f64>() / v.len() as f64,
        min: v[0],
        max: v[v.len() - 1],
    })
}

/// Variability of one statistic across repetitions.
#[derive(Debug, Clone, Serialize)]
pub struct Spread {
    pub median: f64,
    pub min: f64,
    pub max: f64,
}

pub fn spread(values: &[f64]) -> Option<Spread> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    let median = if v.len() % 2 == 1 {
        v[mid]
    } else {
        (v[mid - 1] + v[mid]) / 2.0
    };
    Some(Spread {
        median,
        min: v[0],
        max: v[v.len() - 1],
    })
}

/// xorshift64* — deterministic, fast, not cryptographic. Payloads only need
/// to be reproducible and incompressible-looking.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // splitmix64 is a bijection, so distinct seeds give distinct states;
        // xorshift needs a non-zero state.
        let z = splitmix64(seed);
        Rng(if z == 0 { 0x9E37_79B9_7F4A_7C15 } else { z })
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for chunk in out.chunks_mut(8) {
            let v = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
        out
    }
}

fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Payload `index` of a stream identified by (`seed`, `tag`).
pub fn payload(seed: u64, tag: u64, index: u64, len: usize) -> Vec<u8> {
    let mut r = Rng::new(splitmix64(splitmix64(seed) ^ tag) ^ index);
    r.bytes(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        let d = dist(&v).unwrap();
        assert_eq!(
            (d.p50, d.p95, d.p99, d.min, d.max),
            (50.0, 95.0, Some(99.0), 1.0, 100.0)
        );
        let d = dist(&[3.0, 1.0, 2.0]).unwrap();
        assert_eq!((d.p50, d.p95, d.p99), (2.0, 3.0, None));
        assert!(dist(&[]).is_none());
    }

    #[test]
    fn spread_of_even_and_odd_counts() {
        let s = spread(&[3.0, 1.0, 2.0]).unwrap();
        assert_eq!((s.median, s.min, s.max), (2.0, 1.0, 3.0));
        assert_eq!(spread(&[1.0, 4.0]).unwrap().median, 2.5);
    }

    #[test]
    fn payloads_are_deterministic_and_distinct() {
        assert_eq!(payload(42, 1, 0, 100), payload(42, 1, 0, 100));
        assert_ne!(payload(42, 1, 0, 100), payload(42, 1, 1, 100));
        assert_ne!(payload(42, 1, 0, 100), payload(43, 1, 0, 100));
        assert_ne!(payload(42, 1, 0, 100), payload(42, 2, 0, 100));
        let mut seen = std::collections::HashSet::new();
        for i in 0..1000 {
            assert!(seen.insert(payload(7, 3, i, 16)), "collision at {i}");
        }
        assert_eq!(payload(1, 2, 3, 13).len(), 13);
    }
}
