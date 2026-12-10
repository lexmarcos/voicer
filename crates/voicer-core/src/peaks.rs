//! Waveform peak pyramid.
//!
//! Level 0 holds one cell (min, max, rms) per 64 samples; each next level halves the count. A
//! cell is 6 bytes, so a pyramid costs about `n / 32 × 6 ≈ 0.19 B` per sample: 32.4 MB for a
//! 60-minute take. Values are quantized to i16, rounding min down and max up, so a drawn column
//! always covers the true extremes.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::limits::PEAK_CACHE_BYTES;

pub const BASE: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeakCell {
    pub min: i16,
    pub max: i16,
    pub rms: i16,
}

/// A column ready to draw, in linear sample units (−1..1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Column {
    pub min: f32,
    pub max: f32,
    pub rms: f32,
}

const Q: f32 = 32767.0;

fn q_down(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * Q).floor() as i16
}
fn q_up(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * Q).ceil() as i16
}
fn dq(x: i16) -> f32 {
    x as f32 / Q
}

pub struct PeakPyramid {
    len: usize,
    levels: Vec<Box<[PeakCell]>>,
}

impl PeakPyramid {
    pub fn build(samples: &[f32]) -> Self {
        let mut levels: Vec<Box<[PeakCell]>> = Vec::new();
        let l0: Box<[PeakCell]> = samples
            .chunks(BASE)
            .map(|c| {
                let (mut mn, mut mx, mut sq) = (f32::INFINITY, f32::NEG_INFINITY, 0.0f32);
                for &v in c {
                    mn = mn.min(v);
                    mx = mx.max(v);
                    sq += v * v;
                }
                PeakCell { min: q_down(mn), max: q_up(mx), rms: q_up((sq / c.len() as f32).sqrt()) }
            })
            .collect();
        levels.push(l0);
        while levels.last().unwrap().len() > 1 {
            let prev = levels.last().unwrap();
            let next: Box<[PeakCell]> = prev
                .chunks(2)
                .map(|p| {
                    let ms = p.iter().map(|c| dq(c.rms).powi(2)).sum::<f32>() / p.len() as f32;
                    PeakCell {
                        min: p.iter().map(|c| c.min).min().unwrap(),
                        max: p.iter().map(|c| c.max).max().unwrap(),
                        rms: q_up(ms.sqrt()),
                    }
                })
                .collect();
            levels.push(next);
        }
        PeakPyramid { len: samples.len(), levels }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.len() * std::mem::size_of::<PeakCell>()).sum()
    }

    /// Upper bound of `bytes()` for `n` samples (used by tests and the cache budget).
    pub fn max_bytes_for(n: usize) -> usize {
        let mut cells = n.div_ceil(BASE).max(1);
        let mut total = cells;
        while cells > 1 {
            cells = cells.div_ceil(2);
            total += cells;
        }
        total * std::mem::size_of::<PeakCell>()
    }

    /// Extremes and RMS of `samples[start..end]`. Uses the coarsest level whose cells fit in the
    /// range and raw samples for short ranges. Exact when the range is aligned to the chosen
    /// level's cells; otherwise a slight superset (never misses a peak).
    pub fn column(&self, samples: &[f32], start: usize, end: usize) -> Column {
        let end = end.min(self.len).min(samples.len());
        if start >= end {
            return Column::default();
        }
        let n = end - start;
        if n < BASE * 2 {
            return raw_column(&samples[start..end]);
        }
        // largest level whose block is ≤ n/2, so a column spans at least two cells
        let mut level = 0;
        while level + 1 < self.levels.len() && (BASE << (level + 1)) * 2 <= n {
            level += 1;
        }
        let block = BASE << level;
        let cells = &self.levels[level][start / block..end.div_ceil(block).min(self.levels[level].len())];
        let (mut mn, mut mx, mut ms) = (i16::MAX, i16::MIN, 0.0f32);
        for c in cells {
            mn = mn.min(c.min);
            mx = mx.max(c.max);
            ms += dq(c.rms).powi(2);
        }
        Column { min: dq(mn), max: dq(mx), rms: (ms / cells.len() as f32).sqrt() }
    }

    /// Tiny overview for list thumbnails: `cols` (min, max) pairs as i8.
    pub fn thumbnail(&self, samples: &[f32], cols: usize) -> Vec<(i8, i8)> {
        if self.len == 0 || cols == 0 {
            return vec![(0, 0); cols];
        }
        (0..cols)
            .map(|i| {
                let s = i * self.len / cols;
                let e = ((i + 1) * self.len / cols).max(s + 1);
                let c = self.column(samples, s, e);
                ((c.min * 127.0).round() as i8, (c.max * 127.0).round() as i8)
            })
            .collect()
    }
}

pub fn raw_column(x: &[f32]) -> Column {
    let (mut mn, mut mx, mut sq) = (f32::INFINITY, f32::NEG_INFINITY, 0.0f32);
    for &v in x {
        mn = mn.min(v);
        mx = mx.max(v);
        sq += v * v;
    }
    if x.is_empty() {
        return Column::default();
    }
    Column { min: mn, max: mx, rms: (sq / x.len() as f32).sqrt() }
}

/// LRU cache of pyramids keyed by (take id, content generation), capped in bytes.
pub struct PeakCache {
    entries: VecDeque<((u64, u64), Arc<PeakPyramid>)>,
    bytes: usize,
    budget: usize,
}

impl Default for PeakCache {
    fn default() -> Self {
        Self::with_budget(PEAK_CACHE_BYTES)
    }
}

impl PeakCache {
    pub fn with_budget(budget: usize) -> Self {
        PeakCache { entries: VecDeque::new(), bytes: 0, budget }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn get(&mut self, key: (u64, u64)) -> Option<Arc<PeakPyramid>> {
        let i = self.entries.iter().position(|(k, _)| *k == key)?;
        let e = self.entries.remove(i).unwrap();
        let p = e.1.clone();
        self.entries.push_back(e);
        Some(p)
    }

    pub fn insert(&mut self, key: (u64, u64), p: Arc<PeakPyramid>) {
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == key) {
            let (_, old) = self.entries.remove(i).unwrap();
            self.bytes -= old.bytes();
        }
        // drop stale generations of the same take
        self.entries.retain(|((t, _), old)| {
            let keep = *t != key.0;
            if !keep {
                self.bytes -= old.bytes();
            }
            keep
        });
        self.bytes += p.bytes();
        self.entries.push_back((key, p));
        while self.bytes > self.budget && self.entries.len() > 1 {
            let (_, old) = self.entries.pop_front().unwrap();
            self.bytes -= old.bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn aligned_columns_match_brute_force() {
        let x = noise(100_000, 7);
        let p = PeakPyramid::build(&x);
        for (s, e) in [(0, 128), (64, 1024), (4096, 4096 + 8192), (0, 65_536), (128, 200)] {
            let c = p.column(&x, s, e);
            let r = raw_column(&x[s..e]);
            assert!((c.min - r.min).abs() <= 1.0 / Q + 1e-6, "{s}..{e} min {} vs {}", c.min, r.min);
            assert!((c.max - r.max).abs() <= 1.0 / Q + 1e-6, "{s}..{e} max");
            assert!(c.min <= r.min + 1e-6 && c.max >= r.max - 1e-6);
        }
    }

    #[test]
    fn unaligned_columns_never_miss_peaks() {
        let x = noise(50_000, 3);
        let p = PeakPyramid::build(&x);
        let mut s = 37;
        while s < 49_000 {
            let e = s + 333 + s % 977;
            let (c, r) = (p.column(&x, s, e), raw_column(&x[s..e.min(x.len())]));
            assert!(c.min <= r.min + 1e-6 && c.max >= r.max - 1e-6);
            s = e;
        }
    }

    #[test]
    fn byte_formula_bounds_actual() {
        for n in [0, 1, 63, 64, 65, 1000, 48_000 * 60] {
            let p = PeakPyramid::build(&noise(n, 1));
            assert!(p.bytes() <= PeakPyramid::max_bytes_for(n), "n={n}");
        }
        // 60 min ≈ 32.4 MB
        let b = PeakPyramid::max_bytes_for(crate::limits::MAX_TAKE_SAMPLES);
        assert!(b < 33_000_000, "{b}");
    }

    #[test]
    fn cache_stays_within_budget() {
        let p = Arc::new(PeakPyramid::build(&noise(64 * 100, 1)));
        let each = p.bytes();
        let mut c = PeakCache::with_budget(each * 3);
        for t in 0..10 {
            c.insert((t, 0), p.clone());
            assert!(c.bytes() <= each * 3);
        }
        assert!(c.get((9, 0)).is_some());
        assert!(c.get((0, 0)).is_none());
        // a new generation replaces the old one of the same take
        c.insert((9, 1), p.clone());
        assert!(c.get((9, 0)).is_none());
    }

    #[test]
    fn thumbnail_shape() {
        let x: Vec<f32> = (0..10_000).map(|i| if i < 5000 { 0.0 } else { 0.9 }).collect();
        let p = PeakPyramid::build(&x);
        let t = p.thumbnail(&x, 4);
        assert_eq!(t.len(), 4);
        assert_eq!(t[0], (0, 0));
        assert!(t[3].1 >= 114);
    }
}
