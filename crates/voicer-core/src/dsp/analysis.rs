//! Frame levels and a speech/non-speech decision tuned to *not* miss speech.
//!
//! The signal is measured in 10 ms frames in two bands:
//! - **full** (above 80 Hz, so rumble and hum do not look like speech), and
//! - **high** (above 3 kHz), which is where weak fricatives (“s”, “f”, “x”) and breathy word
//!   endings live. They are often 20–30 dB below the vowels in the full band but stand out
//!   clearly here, so a frame counts as speech when *either* band says so.
//!
//! Thresholds are relative to the take itself: the noise floor and the speech level are low and
//! high percentiles of the frame levels. When the two are too close to tell apart (very noisy
//! recordings, music), [`Profile::separable`] is false and callers should not cut anything.
//!
//! Memory: one `f32` per frame per band, i.e. 400 bytes per second per band — 2.88 MB for both
//! bands of a 60-minute take ([`crate::limits::DSP_LEVELS_BYTES`]).

use super::{Biquad, Cancelled, Progress, to_db};
use crate::audio::SAMPLE_RATE;

/// 10 ms at 48 kHz.
pub const FRAME: usize = SAMPLE_RATE as usize / 100;
/// Levels never go below this (digital silence).
pub const MIN_DB: f32 = -100.0;
/// Speech must be at least this far above the floor to be told apart from it.
pub const MIN_RANGE_DB: f32 = 12.0;

#[derive(Clone, Debug, Default)]
pub struct Levels {
    /// dBFS per frame, full band (> 80 Hz).
    pub full: Vec<f32>,
    /// dBFS per frame, high band (> 3 kHz).
    pub high: Vec<f32>,
}

impl Levels {
    pub fn len(&self) -> usize {
        self.full.len()
    }

    pub fn is_empty(&self) -> bool {
        self.full.is_empty()
    }
}

pub fn frames(samples: usize) -> usize {
    samples.div_ceil(FRAME)
}

/// Measure `x` in [`FRAME`]-sample frames. Reports progress from `p0` to `p1`.
pub fn levels(x: &[f32], progress: &Progress, p0: f64, p1: f64) -> Result<Levels, Cancelled> {
    let sr = SAMPLE_RATE as f64;
    let mut lo = Biquad::highpass(sr, 80.0, std::f64::consts::FRAC_1_SQRT_2);
    // Two cascaded sections: a steep enough skirt that vowels (strong below 1 kHz) stay out.
    let mut hi1 = Biquad::highpass(sr, 3000.0, std::f64::consts::FRAC_1_SQRT_2);
    let mut hi2 = Biquad::highpass(sr, 3000.0, std::f64::consts::FRAC_1_SQRT_2);
    let n = frames(x.len());
    let mut out = Levels { full: Vec::with_capacity(n), high: Vec::with_capacity(n) };
    for (k, chunk) in x.chunks(FRAME).enumerate() {
        let (mut ef, mut eh) = (0.0f64, 0.0f64);
        for &s in chunk {
            let f = lo.run(s) as f64;
            let h = hi2.run(hi1.run(s)) as f64;
            ef += f * f;
            eh += h * h;
        }
        let m = chunk.len() as f64;
        out.full.push(to_db(ef / m).max(MIN_DB));
        out.high.push(to_db(eh / m).max(MIN_DB));
        if k % 4096 == 0 {
            progress.step(p0 + (p1 - p0) * k as f64 / n.max(1) as f64)?;
        }
    }
    Ok(out)
}

/// Where the noise floor and the speech sit, per band.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Profile {
    pub floor_db: f32,
    pub speech_db: f32,
    pub high_floor_db: f32,
    pub high_speech_db: f32,
}

/// The floor is never taken as more than this far below the speech. Gated or already-isolated
/// audio has pauses of digital silence (−100 dB); measured from there, every faint breath or
/// blip would count as speech and split the pause.
pub const MAX_RANGE_DB: f32 = 50.0;

impl Profile {
    pub fn of(levels: &Levels) -> Profile {
        let speech_db = percentile(&levels.full, 0.95);
        let high_speech_db = percentile(&levels.high, 0.95);
        Profile {
            floor_db: percentile(&levels.full, 0.10).max(speech_db - MAX_RANGE_DB),
            speech_db,
            high_floor_db: percentile(&levels.high, 0.10).max(high_speech_db - MAX_RANGE_DB),
            high_speech_db,
        }
    }

    /// Speech and background are far enough apart to separate them reliably.
    pub fn separable(&self) -> bool {
        self.speech_db - self.floor_db >= MIN_RANGE_DB
    }

    /// (open, close) thresholds for the full band.
    fn full_thresholds(&self) -> (f32, f32) {
        let range = (self.speech_db - self.floor_db).max(0.0);
        // A quarter of the way up from the floor, but at least 6 dB above it.
        let open = self.floor_db + (range * 0.25).max(6.0);
        let close = (open - 3.0).max(self.floor_db + 3.0);
        (open, close)
    }

    fn high_thresholds(&self) -> (f32, f32) {
        let range = (self.high_speech_db - self.high_floor_db).max(0.0);
        let open = self.high_floor_db + (range * 0.3).max(9.0);
        (open, open - 3.0)
    }

    /// Full-band level above which a frame is treated as speech (for display).
    pub fn threshold_db(&self) -> f32 {
        self.full_thresholds().0
    }
}

/// Value at fraction `q` of the sorted levels (0 = min, 1 = max).
pub fn percentile(v: &[f32], q: f32) -> f32 {
    if v.is_empty() {
        return MIN_DB;
    }
    let mut s: Vec<f32> = v.to_vec();
    let k = ((s.len() - 1) as f32 * q.clamp(0.0, 1.0)).round() as usize;
    let (_, x, _) = s.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    *x
}

/// How close (in frames) to full-band speech a high-band-only sound must be to count as speech:
/// fricatives open and close words, they do not stand alone in the middle of a pause.
pub const FRICATIVE_REACH: usize = 30;

/// Speech activity per frame, with hysteresis: a frame turns speech on when either band crosses
/// its open threshold and stays on until both fall below their (lower) close thresholds. The high
/// band only counts within [`FRICATIVE_REACH`] of full-band speech, so a faint hiss or blip in the
/// middle of a pause cannot split it.
pub fn activity(levels: &Levels, profile: &Profile) -> Vec<bool> {
    let (fo, fc) = profile.full_thresholds();
    let (ho, hc) = profile.high_thresholds();
    let mut on = false;
    let full: Vec<bool> = levels
        .full
        .iter()
        .map(|&f| {
            on = if on { f >= fc } else { f >= fo };
            on
        })
        .collect();
    // Distance to the nearest full-band speech frame, both ways.
    let n = full.len();
    let mut near = vec![false; n];
    let mut last: Option<usize> = None;
    for i in 0..n {
        if full[i] {
            last = Some(i);
        }
        near[i] = last.is_some_and(|l| i - l <= FRICATIVE_REACH);
    }
    last = None;
    for i in (0..n).rev() {
        if full[i] {
            last = Some(i);
        }
        near[i] |= last.is_some_and(|l| l - i <= FRICATIVE_REACH);
    }
    let mut on = false;
    levels
        .full
        .iter()
        .zip(&levels.high)
        .zip(&near)
        .map(|((&f, &h), &near)| {
            on = if on { f >= fc || (near && h >= hc) } else { f >= fo || (near && h >= ho) };
            on
        })
        .collect()
}

/// Runs of equal values: `(start_frame, end_frame, value)`.
pub fn runs(active: &[bool]) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < active.len() {
        let v = active[i];
        let s = i;
        while i < active.len() && active[i] == v {
            i += 1;
        }
        out.push((s, i, v));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::*;

    fn speechy() -> Vec<f32> {
        // 0.5 s noise floor, 0.6 s "vowel", 0.8 s floor, 0.4 s vowel, 0.5 s floor.
        let mut rng = Lcg(7);
        let mut x: Vec<f32> = Vec::new();
        let floor = |n: usize, rng: &mut Lcg| (0..n).map(|_| rng.next() * 0.002).collect::<Vec<_>>();
        x.extend(floor(24_000, &mut rng));
        x.extend(vowel(140.0, &[(700.0, 90.0), (1200.0, 110.0)], 0.6, 0.5));
        x.extend(floor(38_400, &mut rng));
        x.extend(vowel(140.0, &[(500.0, 90.0), (1700.0, 110.0)], 0.4, 0.5));
        x.extend(floor(24_000, &mut rng));
        x
    }

    #[test]
    fn finds_floor_and_speech() {
        let x = speechy();
        let l = levels(&x, &Progress::default(), 0.0, 1.0).unwrap();
        assert_eq!(l.len(), frames(x.len()));
        let p = Profile::of(&l);
        assert!(p.separable(), "{p:?}");
        assert!(p.floor_db < -50.0 && p.speech_db > -25.0, "{p:?}");
        let a = activity(&l, &p);
        let r: Vec<_> = runs(&a).into_iter().filter(|r| r.2).collect();
        assert_eq!(r.len(), 2, "{r:?}");
        // speech found where it is (±2 frames)
        assert!(r[0].0.abs_diff(50) <= 2 && r[0].1.abs_diff(110) <= 2, "{r:?}");
    }

    #[test]
    fn quiet_fricative_counts_as_speech() {
        // A vowel followed by a soft, high "s" (noise above 4.5 kHz at about −54 dB) then floor.
        let mut rng = Lcg(3);
        let mut x: Vec<f32> = (0..24_000).map(|_| rng.next() * 0.001).collect();
        x.extend(vowel(120.0, &[(600.0, 80.0), (1100.0, 100.0)], 0.5, 0.5));
        let mut hp1 = Biquad::highpass(48_000.0, 4500.0, 0.7);
        let mut hp2 = Biquad::highpass(48_000.0, 4500.0, 0.7);
        x.extend((0..9_600).map(|_| hp2.run(hp1.run(rng.next() * 0.004)) + rng.next() * 0.001));
        x.extend((0..24_000).map(|_| rng.next() * 0.001));
        let l = levels(&x, &Progress::default(), 0.0, 1.0).unwrap();
        let p = Profile::of(&l);
        let a = activity(&l, &p);
        // the whole "s" (frames 100..120) is speech
        assert!(a[102..118].iter().all(|v| *v), "{:?}", &a[95..125]);
        // and the full band alone would have missed most of it
        let full_only = (102..118).filter(|&i| l.full[i] >= p.threshold_db()).count();
        assert!(full_only < 16, "fricative should be weak in the full band");
    }

    #[test]
    fn noise_only_is_not_separable() {
        let mut rng = Lcg(1);
        let x: Vec<f32> = (0..96_000).map(|_| rng.next() * 0.1).collect();
        let l = levels(&x, &Progress::default(), 0.0, 1.0).unwrap();
        assert!(!Profile::of(&l).separable());
    }

    #[test]
    fn runs_split() {
        assert_eq!(runs(&[true, true, false, true]), vec![(0, 2, true), (2, 3, false), (3, 4, true)]);
        assert!(runs(&[]).is_empty());
    }
}
