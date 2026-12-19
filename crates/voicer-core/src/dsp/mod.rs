//! Speech-oriented processing behind the voice tools: shortening pauses, repairing mouth clicks,
//! changing speed and changing pitch.
//!
//! Everything here is pure (no UI, no globals) and is meant to run off the UI thread. Long loops
//! report progress and poll for cancellation through [`Progress`].
//!
//! Working memory is bounded per tool and never grows with the take beyond the output buffer
//! itself; see each module's header and the table in [`crate::limits`].

pub mod analysis;
pub mod declick;
pub mod formant;
pub mod lpc;
pub mod pitch;
pub mod silence;
pub mod sinc;
pub mod stretch;

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Shared between a running job and the UI: progress in ‰ and a cancel flag.
#[derive(Default, Debug)]
pub struct Progress {
    permille: AtomicU32,
    cancel: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cancelado")]
pub struct Cancelled;

impl Progress {
    pub fn set(&self, frac: f64) {
        self.permille.store((frac.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
    }

    /// 0..1.
    pub fn get(&self) -> f32 {
        self.permille.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Report progress and bail out if the job was cancelled.
    pub fn step(&self, frac: f64) -> Result<(), Cancelled> {
        self.set(frac);
        if self.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    }
}

pub fn to_db(power: f64) -> f32 {
    (10.0 * (power + 1e-12).log10()) as f32
}

pub fn db_to_amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Periodic Hann window: overlapping copies at a hop of `n/2` (or `n/4`) sum to a constant.
pub fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n as f32).cos()).collect()
}

/// Gains for a crossfade at position `t` in 0..=1: `(fade_out, fade_in)`.
///
/// `equal_power` keeps the level of uncorrelated material (room tone either side of a cut);
/// linear keeps the level of correlated material (the same sound before and after processing).
pub fn xfade_gains(t: f32, equal_power: bool) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    if equal_power {
        let a = t * PI / 2.0;
        (a.cos(), a.sin())
    } else {
        (1.0 - t, t)
    }
}

/// Second-order section (RBJ cookbook), direct form I, f64 state.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    pub fn highpass(sample_rate: f64, freq: f64, q: f64) -> Biquad {
        let w = 2.0 * std::f64::consts::PI * freq / sample_rate;
        let (sw, cw) = w.sin_cos();
        let alpha = sw / (2.0 * q);
        let a0 = 1.0 + alpha;
        Biquad {
            b0: (1.0 + cw) / 2.0 / a0,
            b1: -(1.0 + cw) / a0,
            b2: (1.0 + cw) / 2.0 / a0,
            a1: -2.0 * cw / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y as f32
    }
}

/// Blend the edges of a processed copy of `orig` back into the original over `fade` samples, so a
/// processed selection joins its untouched neighbours without a step. `at_start`/`at_end` say
/// whether that edge touches the take boundary (nothing to blend with there).
///
/// `new` may be longer or shorter than `orig` (speed change): the head blends with the head of
/// `orig`, the tail with its tail, which is the same moment in time for every tool here.
pub fn blend_seams(orig: &[f32], new: &mut [f32], fade: usize, at_start: bool, at_end: bool) {
    let f = fade.min(orig.len() / 2).min(new.len() / 2);
    if f < 2 {
        return;
    }
    if !at_start {
        for i in 0..f {
            let (go, gi) = xfade_gains(i as f32 / (f - 1) as f32, false);
            new[i] = orig[i] * go + new[i] * gi;
        }
    }
    if !at_end {
        let (no, nn) = (orig.len(), new.len());
        for i in 0..f {
            let (gn, go) = xfade_gains(i as f32 / (f - 1) as f32, false);
            new[nn - f + i] = new[nn - f + i] * gn + orig[no - f + i] * go;
        }
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use crate::audio::SAMPLE_RATE;

    pub const SR: f32 = SAMPLE_RATE as f32;

    /// Deterministic white noise in −1..1.
    pub struct Lcg(pub u32);
    impl Lcg {
        pub fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        }
    }

    pub fn sine(freq: f32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(secs * SR) as usize).map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / SR).sin()).collect()
    }

    pub fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt() as f32
    }

    /// Dominant frequency by counting positive-going zero crossings (fine for clean tones).
    pub fn zc_freq(x: &[f32]) -> f32 {
        let mut n = 0usize;
        let (mut first, mut last) = (None, 0usize);
        for i in 1..x.len() {
            if x[i - 1] < 0.0 && x[i] >= 0.0 {
                // linear interpolation of the crossing point is not needed at this precision
                n += 1;
                first.get_or_insert(i);
                last = i;
            }
        }
        match first {
            Some(f) if n > 1 => (n - 1) as f32 * SR / (last - f) as f32,
            _ => 0.0,
        }
    }

    /// Harmonic "voice": a pulse train at `f0` through two resonances (formants), with a slow
    /// syllable envelope. Good enough to exercise speech-oriented code.
    pub fn vowel(f0: f32, formants: &[(f32, f32)], secs: f32, amp: f32) -> Vec<f32> {
        let n = (secs * SR) as usize;
        let mut src = vec![0.0f32; n];
        let period = SR / f0;
        let mut next = 0.0f32;
        for (i, s) in src.iter_mut().enumerate() {
            if i as f32 >= next {
                *s = 1.0;
                next += period;
            }
        }
        // Two-pole resonators in series.
        let mut y = src;
        for &(fc, bw) in formants {
            let r = (-std::f32::consts::PI * bw / SR).exp();
            let th = 2.0 * std::f32::consts::PI * fc / SR;
            let (a1, a2) = (-2.0 * r * th.cos(), r * r);
            let (mut y1, mut y2) = (0.0f32, 0.0f32);
            for v in y.iter_mut() {
                let o = *v - a1 * y1 - a2 * y2;
                y2 = y1;
                y1 = o;
                *v = o;
            }
        }
        let peak = y.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-9);
        // 15 ms fades: a voice starts and stops smoothly, it does not step.
        let fade = (0.015 * SR) as usize;
        let n = y.len();
        y.iter()
            .enumerate()
            .map(|(i, v)| {
                let g = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
                v / peak * amp * g
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hann_overlap_adds_to_one() {
        let w = hann(64);
        for i in 0..32 {
            assert!((w[i] + w[i + 32] - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn seams_meet_the_original_at_the_edges() {
        let orig = vec![1.0f32; 100];
        let mut new = vec![0.0f32; 80];
        blend_seams(&orig, &mut new, 10, false, false);
        assert_eq!(new[0], 1.0);
        assert_eq!(new[79], 1.0);
        assert_eq!(new[40], 0.0);
        let mut new = vec![0.0f32; 80];
        blend_seams(&orig, &mut new, 10, true, true);
        assert!(new.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn progress_cancels() {
        let p = Progress::default();
        assert!(p.step(0.5).is_ok());
        assert!((p.get() - 0.5).abs() < 1e-3);
        p.cancel();
        assert_eq!(p.step(0.6), Err(Cancelled));
    }
}
