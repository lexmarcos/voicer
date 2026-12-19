//! Arbitrary-ratio resampling with a windowed-sinc kernel, streaming.
//!
//! Used to read a time-stretched signal faster or slower (pitch shift) and to change speed
//! "like tape" (pitch follows speed). Ratios here are irrational (2^(n/12)), which rules out the
//! fixed-ratio FFT resampler used at the device and file boundaries.
//!
//! The kernel is a Blackman–Harris-windowed sinc with 16 zero crossings each side, its cutoff
//! lowered to the output Nyquist when reading faster (anti-aliasing). It is tabulated at 512
//! fractional phases and interpolated linearly between them.
//!
//! Memory: the table (≤ 513 × 66 f32 ≈ 135 KB at the steepest ratio used) plus the input still
//! needed by the kernel, which is drained as output is produced.

use std::f64::consts::PI;

const ZEROS: f64 = 16.0;
const PHASES: usize = 512;
/// Keep this much headroom below Nyquist for the filter's transition band.
const ROLLOFF: f64 = 0.94;
const OUT_CHUNK: usize = 4096;

pub struct Resampler {
    /// Input samples advanced per output sample.
    step: f64,
    /// Kernel half-width in input samples.
    half: usize,
    taps: usize,
    table: Vec<f32>,
    /// Input from absolute index `base` on (negative indices are the zero pre-roll).
    buf: Vec<f32>,
    base: isize,
    produced: usize,
    total: usize,
    out: Vec<f32>,
}

fn blackman_harris(u: f64) -> f64 {
    // u in [-1, 1]
    let t = PI * (u + 1.0); // 0..2π
    0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()
}

impl Resampler {
    /// `step` = input samples per output sample (> 1 reads faster: higher pitch / shorter).
    /// Produces exactly `total` samples.
    pub fn new(step: f64, total: usize) -> Resampler {
        assert!(step > 0.0 && step.is_finite());
        let cutoff = (1.0 / step).min(1.0) * ROLLOFF;
        let half = (ZEROS / cutoff).ceil() as usize;
        let taps = 2 * half;
        let mut table = vec![0.0f32; (PHASES + 1) * taps];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            for m in 0..taps {
                // tap m multiplies input i0 + m, where i0 = floor(t) − half + 1
                let tau = frac + half as f64 - 1.0 - m as f64;
                let u = tau / half as f64;
                let h = if u.abs() >= 1.0 {
                    0.0
                } else {
                    let s = cutoff * tau;
                    let sinc = if s.abs() < 1e-12 { 1.0 } else { (PI * s).sin() / (PI * s) };
                    cutoff * sinc * blackman_harris(u)
                };
                table[p * taps + m] = h as f32;
            }
        }
        Resampler {
            step,
            half,
            taps,
            table,
            buf: vec![0.0; half],
            base: -(half as isize),
            produced: 0,
            total,
            out: Vec::with_capacity(OUT_CHUNK),
        }
    }

    pub fn produced(&self) -> usize {
        self.produced
    }

    fn run(&mut self, flushing: bool, emit: &mut impl FnMut(&[f32])) {
        let end = self.base + self.buf.len() as isize; // first absolute index not yet received
        while self.produced < self.total {
            let t = self.produced as f64 * self.step;
            let ti = t.floor();
            let need = ti as isize + self.half as isize + 1;
            if need > end && !flushing {
                break;
            }
            let i0 = ti as isize - self.half as isize + 1;
            let pos = t - ti;
            let pf = pos * PHASES as f64;
            let p = (pf as usize).min(PHASES - 1);
            let w = (pf - p as f64) as f32;
            let (ta, tb) = (&self.table[p * self.taps..(p + 1) * self.taps], &self.table[(p + 1) * self.taps..]);
            let mut acc = 0.0f32;
            for m in 0..self.taps {
                let idx = i0 + m as isize - self.base;
                if idx < 0 || idx as usize >= self.buf.len() {
                    continue; // zero padding past the end while flushing
                }
                let h = ta[m] + w * (tb[m] - ta[m]);
                acc += self.buf[idx as usize] * h;
            }
            self.out.push(acc);
            self.produced += 1;
            if self.out.len() == OUT_CHUNK {
                emit(&self.out);
                self.out.clear();
            }
        }
        if !self.out.is_empty() {
            emit(&self.out);
            self.out.clear();
        }
        // Drop input the kernel will never look at again.
        let keep_from = (self.produced as f64 * self.step).floor() as isize - self.half as isize + 1;
        let drop = (keep_from - self.base).max(0) as usize;
        if drop > 1 << 16 {
            self.buf.drain(..drop);
            self.base += drop as isize;
        }
    }

    pub fn push(&mut self, input: &[f32], emit: &mut impl FnMut(&[f32])) {
        self.buf.extend_from_slice(input);
        self.run(false, emit);
    }

    /// Produce whatever is still owed, treating input past the end as silence.
    pub fn finish(&mut self, emit: &mut impl FnMut(&[f32])) {
        self.run(true, emit);
    }
}

/// Resample all of `x` to `total` samples, mapping the whole of `x` onto the whole output.
pub fn resample_to(x: &[f32], total: usize) -> Vec<f32> {
    if total == 0 || x.is_empty() {
        return vec![0.0; total];
    }
    let mut r = Resampler::new(x.len() as f64 / total as f64, total);
    let mut out = Vec::with_capacity(total);
    r.push(x, &mut |c| out.extend_from_slice(c));
    r.finish(&mut |c| out.extend_from_slice(c));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::*;

    #[test]
    fn identity_ratio_is_transparent() {
        let x = sine(1000.0, 0.2, 0.5);
        let y = resample_to(&x, x.len());
        let err = x[100..x.len() - 100].iter().zip(&y[100..]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-3, "{err}");
    }

    #[test]
    fn changes_frequency_by_the_ratio() {
        let x = sine(440.0, 1.0, 0.5);
        let up = resample_to(&x, x.len() * 2); // read half as fast: an octave down
        assert!((zc_freq(&up[2000..up.len() - 2000]) - 220.0).abs() < 1.0);
        let down = resample_to(&x, x.len() * 2 / 3); // 1.5× faster: a fifth up
        assert!((zc_freq(&down[2000..down.len() - 2000]) - 660.0).abs() < 2.0);
        assert!((rms(&down[2000..down.len() - 2000]) / rms(&x) - 1.0).abs() < 0.02);
    }

    #[test]
    fn anti_aliases_when_reading_faster() {
        // 20 kHz would fold to 18 kHz at 2× speed; it must be filtered out instead.
        let x = sine(20_000.0, 0.5, 0.5);
        let y = resample_to(&x, x.len() / 2);
        assert!(rms(&y[1000..y.len() - 1000]) < 0.005, "{}", rms(&y[1000..y.len() - 1000]));
    }

    #[test]
    fn streaming_matches_one_shot() {
        let x = sine(300.0, 0.5, 0.5);
        let total = (x.len() as f64 / 1.189).round() as usize;
        let a = resample_to(&x, total);
        let mut r = Resampler::new(x.len() as f64 / total as f64, total);
        let mut b = Vec::new();
        for c in x.chunks(777) {
            r.push(c, &mut |o| b.extend_from_slice(o));
        }
        r.finish(&mut |o| b.extend_from_slice(o));
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(p, q)| (p - q).abs() < 1e-6));
    }
}
